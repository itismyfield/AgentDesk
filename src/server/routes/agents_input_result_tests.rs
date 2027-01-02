use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::super::{AppState, domains};

const REMOTE: &str = "100.64.0.11:50000";
#[cfg(unix)]
const OTHER_PEER: &str = "100.64.0.12:50000";

fn router_with(config: crate::config::Config, pg_pool: Option<sqlx::PgPool>) -> Router {
    let cluster_instance_id = config.cluster.instance_id.clone();
    let broadcast_tx = crate::eventbus::new_broadcast();
    let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
    let state = AppState {
        pg_pool,
        config: Arc::new(config),
        broadcast_tx,
        batch_buffer,
        health_registry: None,
        cluster_instance_id,
    };
    domains::runtime::router(state.clone())
        .merge(domains::ops::router(state.clone()))
        .with_state(state)
}

async fn get_from(
    app: &Router,
    uri: &str,
    peer: Option<&str>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut request = Request::builder().uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if let Some(peer) = peer {
        request = request.extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn local_get(app: &Router, uri: &str) -> (StatusCode, Value) {
    get_from(app, uri, Some("127.0.0.1:50000"), &[]).await
}

type Case<'a> = (
    Option<&'a str>,
    Vec<(&'a str, &'a str)>,
    (StatusCode, Option<&'a str>),
);

#[tokio::test]
async fn direct_input_result_requires_a_local_process_or_the_server_token() {
    let open = router_with(crate::config::Config::default(), None);
    let uri = "/agents/a/input-result?origin_id=G-1";
    let looked_up = (
        StatusCode::SERVICE_UNAVAILABLE,
        Some("postgres pool unavailable"),
    );
    let refused = (StatusCode::FORBIDDEN, Some("caller_not_allowed"));
    #[rustfmt::skip]
    let cases: Vec<Case> = vec![
        (Some("127.0.0.1:50000"), vec![], looked_up),
        (Some("[::1]:50000"), vec![], looked_up),
        (Some(REMOTE), vec![], refused),
        (None, vec![], refused),
        (Some("127.0.0.1:50000"), vec![("x-forwarded-for", "100.64.0.11")], refused),
        (Some("127.0.0.1:50000"), vec![("origin", "https://evil.example")], refused),
    ];
    for (peer, headers, expected) in cases {
        let (status, body) = get_from(&open, uri, peer, &headers).await;
        assert_eq!(
            (status, body["error"].as_str()),
            expected,
            "{peer:?} {headers:?}"
        );
    }
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("server-token".into());
    let guarded = router_with(config, None);
    #[rustfmt::skip]
    let cases = [
        ("Bearer server-token", looked_up),
        ("Bearer other-token", (StatusCode::UNAUTHORIZED, Some("unauthorized"))),
    ];
    for (authorization, expected) in cases {
        let headers = [("authorization", authorization)];
        let (status, body) = get_from(&guarded, uri, Some(REMOTE), &headers).await;
        assert_eq!(
            (status, body["error"].as_str()),
            expected,
            "{authorization}"
        );
    }
}

#[cfg(unix)]
fn queued_input(channel: u64, id: u64) -> crate::services::turn_orchestrator::PendingQueueItem {
    use crate::services::turn_orchestrator::test_support::queue_item;
    queue_item(channel, id, 1, 5, "start")
}

#[cfg(unix)]
async fn hold_inputs(
    provider: crate::domain::provider::ProviderKind,
    channel: u64,
    inputs: &[(u64, &str)],
) -> (
    std::path::PathBuf,
    crate::services::turn_orchestrator::ChannelMailboxHandle,
) {
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, QueuePersistenceContext, v2_queue,
    };
    let id = crate::domain::ids::ChannelId::new(channel);
    let (path, namespace) =
        v2_queue(&QueuePersistenceContext::new(&provider, "", None), id).unwrap();
    let handle = ChannelMailboxRegistry::default().handle(id);
    handle.v2_adopt(path.clone(), namespace).await.unwrap();
    for (message, origin) in inputs {
        let (original, ticket) = (queued_input(channel, *message), format!("t-{message}"));
        if origin.is_empty() {
            handle.v2_admit_ticket(original, ticket).await.unwrap();
            continue;
        }
        let context = json!({"origin":"headless","metadata":{"human_input":{"origin_id":origin}}});
        let admitted = handle.v2_admit_ticket_with_context(original, ticket, context);
        admitted.await.unwrap();
    }
    (path, handle)
}

#[cfg(unix)]
async fn send_held(
    handle: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    provider: &str,
    followers: Vec<crate::services::turn_orchestrator::PendingQueueItem>,
) {
    use crate::services::turn_orchestrator::queued_head::v2_types::{
        AttemptIdentity, AttemptSource, PreparedPayload, TargetIdentity,
    };
    let attempt = AttemptIdentity {
        nonce: format!("sent-{provider}"),
        provider: provider.into(),
        target: TargetIdentity {
            host: "herdr_core".into(),
            owner: "pane".into(),
            root: "/test".into(),
            execution_nonce: "run".into(),
        },
        source: AttemptSource::PreSource {
            expected_session_id: None,
            expected_transcript: None,
            binding_watermark: None,
        },
    };
    let payload = PreparedPayload {
        frame: "frame".into(),
        digest: "digest".into(),
        attribution: json!({}),
        followers,
    };
    let sent = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let key = owner.reserve(attempt, payload)?;
        owner.arm(&key, 0).map(drop)
    });
    sent.await.unwrap();
}

#[cfg(unix)]
pub(in crate::server::routes) fn hold_recorded(channel: u64, message: u64, origins: &[String]) {
    use crate::services::chat::agy_delivery::{LiveReplay, TurnLease};
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let lease = TurnLease {
        key: TurnKey {
            destination: channel.try_into().unwrap(),
            id: message.try_into().unwrap(),
            nonce: uuid::Uuid::new_v4(),
        },
        revision: std::num::NonZeroU64::MIN,
    };
    let recorded = (uuid::Uuid::new_v4(), origins, None);
    let root = crate::config::runtime_root().unwrap();
    LiveReplay::reserve_for_test(&root, &gate, epoch, lease, recorded);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn input_result_follows_the_live_owner_until_terminal_pg() {
    follow_live_owner(true, crate::db::turns::TerminalOutcome::Cancelled).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn input_result_follows_the_live_owner_without_a_server_token_pg() {
    follow_live_owner(false, crate::db::turns::TerminalOutcome::Completed).await;
}

#[cfg(unix)]
pub(in crate::server::routes) async fn registered_node(
    pool: &sqlx::PgPool,
    id: &str,
    address: SocketAddr,
    token: bool,
) -> crate::config::Config {
    use crate::services::cluster::node_registry;

    let mut config = crate::config::Config::default();
    config.server.auth_token = token.then(|| "server-token".into());
    config.cluster.enabled = true;
    config.cluster.instance_id = Some(id.into());
    config.cluster.api_base_url = Some(format!("http://{address}"));
    node_registry::register_boot_for_tests(pool, &config, config.cluster.role)
        .await
        .unwrap();
    config
}

#[cfg(unix)]
pub(in crate::server::routes) fn trust_peer(
    receiver: &mut crate::config::Config,
    peer: &crate::config::Config,
) {
    receiver.cluster.nodes.insert(
        peer.cluster.instance_id.clone().unwrap(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: peer.cluster.api_base_url.clone(),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
        },
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn only_a_verified_forwarder_can_read_input_result_and_cannot_write_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let sender = REMOTE.parse::<SocketAddr>().unwrap();
    let gateway = registered_node(&pool, "gateway", sender, false).await;
    let mut config = crate::config::Config::default();
    config.cluster.enabled = true;
    config.cluster.instance_id = Some("executor".into());
    trust_peer(&mut config, &gateway);
    let app = router_with(config, Some(pool.clone()));
    let uri = "/agents/work/input-result?origin_id=missing";
    let by = ("x-agentdesk-forwarded-by", "gateway");
    let owner = ("x-agentdesk-session-owner", "executor");
    let forwarded = [by, owner];
    assert_eq!(
        get_from(&app, uri, Some(REMOTE), &forwarded).await.0,
        StatusCode::NOT_FOUND
    );
    for (peer, headers) in [
        (None, vec![by, owner]),
        (Some(OTHER_PEER), vec![by, owner]),
        (Some(REMOTE), vec![]),
        (Some(REMOTE), vec![(by.0, "unknown"), owner]),
        (Some(REMOTE), vec![by, (by.0, "unknown"), owner]),
        (Some(REMOTE), vec![by, owner, (owner.0, "unknown")]),
        (Some(REMOTE), vec![by, owner, ("via", "proxy")]),
        (Some(REMOTE), vec![by, owner, ("forwarded", "for=unknown")]),
        (
            Some(REMOTE),
            vec![by, owner, ("x-forwarded-for", "unknown")],
        ),
        (
            Some("127.0.0.1:50000"),
            vec![by, owner, ("x-forwarded-for", "100.64.0.11")],
        ),
        (
            Some(REMOTE),
            vec![by, owner, ("origin", "https://evil.example")],
        ),
    ] {
        let (status, body) = get_from(&app, uri, peer, &headers).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "caller_not_allowed");
    }
    for request in [
        Request::head(uri),
        Request::post("/agents/work/turn/deliver"),
        Request::post("/agents/work/remote-requests"),
    ] {
        let request = request
            .extension(ConnectInfo(sender))
            .header(by.0, by.1)
            .header(owner.0, owner.1)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn follow_live_owner(token: bool, outcome: crate::db::turns::TerminalOutcome) {
    use crate::db::agents::insert_agent_channels_for_tests as bind;
    use crate::domain::provider::ProviderKind::Codex;
    use crate::services::agents::delegation::{DelegationTerms, handoff_origin, record_target};
    use crate::services::cluster::intake_router_hook::owner_record::*;
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let gateway_root = tempfile::tempdir().unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7340823;
    let raw = channel.to_string();
    bind(&pool, "work", None, Some(&raw)).await;
    bind(&pool, "other", Some("7340824"), None).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _allowed = allow_loopback_for_test(address);
    let sender = REMOTE.parse::<SocketAddr>().unwrap();
    let mut config = registered_node(&pool, "executor", address, token).await;
    let mut gateway = registered_node(&pool, "gateway", sender, token).await;
    trust_peer(&mut gateway, &config);
    if !token {
        trust_peer(&mut config, &gateway);
    }
    let identity = OwnerIdentity::new("codex", &raw);
    let mut tx = pool.begin().await.unwrap();
    let acquired = acquire_owner_in_tx(&mut tx, &identity, "executor")
        .await
        .unwrap();
    assert!(matches!(acquired, AcquireOutcome::AcquiredLocal { .. }));
    tx.commit().await.unwrap();
    let peer = Router::new()
        .nest("/api", router_with(config, Some(pool.clone())))
        .layer(axum::Extension(ConnectInfo(sender)));
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    let gateway = router_with(gateway, Some(pool.clone()));
    let ask = async |uri: &str| {
        let get = async {
            if token {
                let headers = [("authorization", "Bearer server-token")];
                get_from(&gateway, uri, None, &headers).await
            } else {
                local_get(&gateway, uri).await
            }
        };
        let mut get = std::pin::pin!(get);
        let request = std::future::poll_fn(|cx| {
            let _gateway = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                gateway_root.path(),
            );
            get.as_mut().poll(cx)
        });
        await_within(request, WAIT_CAP).await
    };
    let origin = "G+remote";
    let uri = "/agents/work/input-result?origin_id=G%2Bremote";
    let mut request = handoff_origin(&pool, "other", "work", true, Some(origin), None, None)
        .await
        .unwrap();
    let terms = DelegationTerms::from_request(true, "other", None, None, None).unwrap();
    record_target(
        &pool,
        request.metadata.as_ref(),
        channel,
        &terms,
        request.route.as_mut(),
    )
    .await
    .unwrap();
    request.route.unwrap().commit().await.unwrap();
    let (status, unstarted) = ask(uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{unstarted}");
    assert_eq!(unstarted["error"], "origin_not_found");
    let (_queue, handle) = hold_inputs(Codex, channel, &[(77, origin)]).await;
    let (status, accepted) = ask(uri).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["consumption"], "accepted");
    hold_recorded(channel, 77, &[origin.to_string()]);
    handle
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            owner.grant_front(&front)?;
            let claim = owner.claim_turn(77, &front).ok_or("no claim")?;
            owner
                .hand_off_claimed((&claim, owner.claim_number()), 0)
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let (status, running) = ask("/agents/auto/input-result?origin_id=G%2Bremote").await;
    assert_eq!(status, StatusCode::OK, "{running}");
    assert_eq!(running["agent_id"], "work");
    assert_eq!(running["origin_id"], origin);
    assert_eq!(running["channel_id"].as_str(), Some(raw.as_str()));
    assert_eq!(running["consumption"], "consumed");
    let turn = format!("discord:{channel}:77");
    assert_eq!(running["execution_id"], turn);
    assert_eq!(running.get("terminal"), Some(&Value::Null));
    for path in [
        "/agents/work/input-result?origin_id=missing",
        "/agents/other/input-result?origin_id=G%2Bremote",
    ] {
        let (status, absent) = ask(path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{absent}");
        assert_eq!(absent["error"], "origin_not_found");
    }
    if !token {
        registered_node(&pool, "gateway", OTHER_PEER.parse().unwrap(), false).await;
        let logs = tempfile::NamedTempFile::new_in(gateway_root.path()).unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let _capture = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .without_time()
                .with_max_level(tracing::Level::WARN)
                .with_writer(Arc::new(logs.reopen().unwrap()))
                .finish(),
        );
        let (status, unknown) = ask(uri).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(unknown["reason"], "owner_unavailable");
        let warnings = std::fs::read_to_string(logs.path()).unwrap();
        let mut denials = warnings
            .lines()
            .filter(|line| line.contains("caller_not_allowed"));
        let warning = denials.next().expect("missing peer rejection");
        assert!(denials.next().is_none());
        assert!(warning.contains("403"));
        for private in [origin, "G%2Bremote", &sender.ip().to_string(), &raw] {
            assert!(!warning.contains(private));
        }
    }
    server.abort();
    let _ = await_within(server, WAIT_CAP).await;
    let (status, unknown) = ask(uri).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{unknown}");
    assert_eq!(unknown["error"], "input_result_unavailable");
    assert_eq!(unknown["reason"], "owner_unavailable");
    commit_receipt(&pool, &turn, &raw, "codex", origin, outcome, Some("work")).await;
    let (status, done) = ask(uri).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["terminal"]["outcome"], outcome.as_str());
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn owner_records_alone_answer_for_every_bound_channel_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (primary, counterpart) = (7_340_101_u64, 7_340_102_u64);
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "origin-agent",
        Some(&primary.to_string()),
        Some(&counterpart.to_string()),
    )
    .await;
    let app = router_with(crate::config::Config::default(), Some(pool.clone()));
    let ask = |origin: &str| format!("/agents/origin-agent/input-result?origin_id={origin}");

    use crate::domain::provider::ProviderKind::{Claude, Codex};
    let (queue, claude) = hold_inputs(Claude, primary, &[(55, "G-primary")]).await;
    let held = [(66, "G-counter"), (67, "G-both")];
    let (_, codex) = hold_inputs(Codex, counterpart, &held).await;
    let inputs = [
        ("G-primary", primary, 55),
        ("G-counter", counterpart, 66),
        ("G-both", counterpart, 66),
    ];
    for (origin, channel, _) in inputs {
        let (status, body) = local_get(&app, &ask(origin)).await;
        assert_eq!(status, StatusCode::OK, "{origin}: {body}");
        assert_eq!(body["consumption"], "accepted", "{origin}: {body}");
        assert_eq!(body["channel_id"], channel.to_string(), "{origin}: {body}");
        assert_eq!(body["execution_id"], Value::Null, "{origin}: {body}");
    }
    send_held(&claude, "claude", Vec::new()).await;
    send_held(&codex, "codex", vec![queued_input(counterpart, 67)]).await;
    for (origin, channel, message) in inputs {
        let (status, body) = local_get(&app, &ask(origin)).await;
        let execution = format!("discord:{channel}:{message}");
        assert_eq!(status, StatusCode::OK, "{origin}: {body}");
        assert_eq!(
            body,
            json!({"ok": true, "contract": "input-result-v1", "origin_id": origin,
                "agent_id": "origin-agent", "channel_id": channel.to_string(),
                "consumption": "consumed", "execution_id": execution, "turn_id": execution,
                "terminal": null}),
            "{origin}"
        );
    }

    let confirmed = chrono::DateTime::parse_from_rfc3339("2026-10-28T01:02:03Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let ids = vec!["G-primary".to_string()];
    let done = crate::db::turns::TurnReceipt {
        turn_id: &format!("discord:{primary}:55"),
        channel_id: &primary.to_string(),
        agent_id: Some("origin-agent"),
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &ids,
        outcome: crate::db::turns::TerminalOutcome::Cancelled,
        confirmed_at: confirmed,
    };
    crate::db::turns::record_turn_receipt(&pool, &done)
        .await
        .unwrap();
    let (status, body) = local_get(&app, &ask("G-primary")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        json!({
            "outcome": body["terminal"]["outcome"],
            "confirmed_at": body["terminal"]["confirmed_at"],
            "final_answer_text": body["terminal"]["final_answer_text"],
            "final_answer_boundary": body["terminal"]["final_answer_boundary"],
            "final_answer_source": body["terminal"]["final_answer_source"],
        }),
        json!({"outcome": "cancelled", "confirmed_at": "2026-10-28T01:02:03+00:00",
            "final_answer_text": null, "final_answer_boundary": null, "final_answer_source": null}),
        "a committed receipt answers even while the queue still holds the input"
    );

    sqlx::query(
        "INSERT INTO turns_archive (turn_id, channel_id, agent_id, started_at, finished_at,
            consumed_origin_ids, terminal_outcome, terminal_confirmed_at)
         VALUES ($1, $2, 'origin-agent', $3, $3, ARRAY['G-archived'], 'empty', $3)",
    )
    .bind(format!("discord:{counterpart}:9"))
    .bind(counterpart.to_string())
    .bind(confirmed)
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = local_get(&app, &ask("G-archived")).await;
    assert_eq!(
        (status, body["terminal"]["outcome"].as_str()),
        (StatusCode::OK, Some("empty")),
        "{body}"
    );

    sqlx::query(
        "INSERT INTO imsg_reply_obligations (origin_id, agent_id, channel_id, person_id,
            request_hash, opened_at, expires_at, admission, admission_kind, admission_result,
            delivery_confirmed, admitted_turn_id)
         VALUES ('G-status-only', 'origin-agent', $1, 200, 'h', NOW(), NOW() + INTERVAL '24 hours',
            'admitted', 'started', $2, TRUE, $3)",
    )
    .bind(primary.to_string())
    .bind(json!({"status": 200, "body": {"ok": true, "delivery": "started"}}))
    .bind(format!("discord:{primary}:77"))
    .execute(&pool)
    .await
    .unwrap();
    for origin in ["G-status-only", "G-never"] {
        let (status, body) = local_get(&app, &ask(origin)).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::NOT_FOUND, Some("origin_not_found")),
            "{origin}: {body}"
        );
    }
    let (status, body) = local_get(
        &app,
        "/agents/no-such-agent/input-result?origin_id=G-primary",
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::NOT_FOUND, Some("agent_not_found"))
    );

    std::fs::write(&queue, "{not json").unwrap();
    let (status, body) = local_get(&app, &ask("G-never")).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("input_result_unavailable")
        )
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_queued_origin_reads_accepted_then_its_owed_receipt_pg() {
    use crate::domain::ids::ChannelId;
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, QueuePersistenceContext};
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_340_601_u64;
    let insert = crate::db::agents::insert_agent_channels_for_tests;
    insert(&pool, "owed-agent", Some(&channel.to_string()), None).await;
    let app = router_with(crate::config::Config::default(), Some(pool.clone()));
    let uri = "/agents/owed-agent/input-result?origin_id=G-owed";
    let (_, _other) = hold_inputs(
        crate::domain::provider::ProviderKind::Codex,
        channel,
        &[(54, "G-other")],
    )
    .await;
    let (status, other) =
        local_get(&app, "/agents/owed-agent/input-result?origin_id=G-other").await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(other["consumption"], "accepted");

    let persistence =
        QueuePersistenceContext::new(&crate::domain::provider::ProviderKind::Claude, "", None);
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&persistence, ChannelId::new(channel))
            .unwrap();
    let handle = ChannelMailboxRegistry::default().handle(ChannelId::new(channel));
    handle.v2_adopt(path, namespace).await.unwrap();
    let id = 8_000_000_000_000_340_601_u64;
    let original = serde_json::from_value(json!({"author_id":1,"message_id":id,
        "source_message_ids":[id],"channel_id":channel,"queued_generation":5,"text":"start"}))
    .unwrap();
    let context = json!({"origin":"headless","metadata":{"human_input":{"origin_id":"G-owed"}}});
    let admitted = handle.v2_admit_ticket_with_context(original, "t-owed".into(), context);
    admitted.await.unwrap();
    let (status, body) = local_get(&app, uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"ok": true, "contract": "input-result-v1", "origin_id": "G-owed",
            "agent_id": "owed-agent", "channel_id": channel.to_string(), "consumption": "accepted",
            "execution_id": null, "turn_id": null, "terminal": null})
    );

    let lookup = "/agents/auto/input-result?origin_id=G-owed";
    let (status, missing) = local_get(&app, lookup).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "origin_not_found");
    let handoff = crate::services::agents::delegation::handoff_origin(
        &pool,
        "owed-agent",
        "owed-agent",
        true,
        Some("G-owed"),
        None,
        None,
    )
    .await
    .unwrap();
    handoff.route.unwrap().commit().await.unwrap();
    assert_eq!(local_get(&app, lookup).await, (StatusCode::OK, body));

    assert_eq!(
        handle.clear(persistence).await.discarded_message_ids.len(),
        1
    );
    let owed = handle.v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.owed_drops()));
    let at = owed.await.unwrap()[0].at_ms as i64;
    let at = chrono::DateTime::from_timestamp_millis(at).unwrap();
    let (status, body) = local_get(&app, uri).await;
    let execution = format!("discord:{channel}:{id}");
    assert_eq!(
        (status, &body["execution_id"]),
        (StatusCode::OK, &json!(execution)),
        "{body}"
    );
    assert_eq!(body["terminal"]["outcome"], "cancelled");
    let confirmed = body["terminal"]["confirmed_at"].as_str().unwrap();
    let confirmed = chrono::DateTime::parse_from_rfc3339(confirmed).unwrap();
    assert_eq!(confirmed, at);
    check_retained_cap(&app, &pool, &handle, channel).await;
    check_rejected_start(&app, &pool, &handle, channel).await;

    pool.close().await;
    let (status, body) = local_get(&app, uri).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("input_result_unavailable")
        )
    );
    db.drop().await;
}

#[cfg(unix)]
async fn check_retained_cap(
    app: &Router,
    pool: &sqlx::PgPool,
    handle: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    channel: u64,
) {
    use crate::db::turns::TerminalOutcome;
    use crate::domain::ids::ChannelId;
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    use crate::services::queue::settle_v2_drops;
    use crate::services::turn_orchestrator::test_support::queue_item;
    let _switch = force_pre_key_hold_for_test(channel);
    let id = 8_000_000_000_000_340_602_u64;
    let original = queue_item(channel, id, 1, 6, "waiting");
    let origin = "G-retained";
    let context = json!({"origin":"headless","source":"wake-watch","metadata":{"human_input":{"origin_id":origin}}});
    handle
        .v2_admit_ticket_with_context(original, "cap".into(), context)
        .await
        .unwrap();
    let started = (chrono::Utc::now() - chrono::Duration::days(91)).timestamp_millis() as u64;
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            let hold = owner.hold_readiness(&front, "missing_launch", started)?;
            assert_eq!(hold.due_at_ms, started + 600_000);
            owner.tick(hold.due_at_ms)
        })
        .await
        .unwrap();
    let uri = "/agents/owed-agent/input-result?origin_id=G-retained";
    let expected = json!({"ok":true,"contract":"input-result-v1","origin_id":origin,
        "agent_id":"owed-agent","channel_id":channel.to_string(),"consumption":"retained",
        "retained_reason":"readiness_cap: missing_launch","execution_id":null,"turn_id":null,"terminal":null});
    assert_eq!(
        local_get(app, uri).await,
        (StatusCode::OK, expected.clone())
    );
    settle_v2_drops(Some(pool), handle, "claude", ChannelId::new(channel)).await;
    assert!(
        handle
            .v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.owed_drops().is_empty()))
            .await
            .unwrap()
    );
    assert_eq!(
        local_get(app, uri).await,
        (StatusCode::OK, expected.clone())
    );
    crate::services::maintenance::jobs::db_retention::db_retention_job(pool)
        .await
        .unwrap();
    let archived: String =
        sqlx::query_scalar("SELECT retained_reason FROM turns_archive WHERE turn_id=$1")
            .bind(format!("discord:{channel}:{id}"))
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(archived, expected["retained_reason"].as_str().unwrap());
    assert_eq!(local_get(app, uri).await, (StatusCode::OK, expected));
    let execution = format!("discord:{channel}:7");
    commit_receipt(
        pool,
        &execution,
        &channel.to_string(),
        "claude",
        "G-executed",
        TerminalOutcome::Failed,
        Some("owed-agent"),
    )
    .await;
    let (status, failure) =
        local_get(app, "/agents/owed-agent/input-result?origin_id=G-executed").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(failure["consumption"], "consumed");
    assert_eq!(failure["execution_id"], execution);
    assert_eq!(failure["terminal"]["outcome"], "failed");
    assert!(failure.get("retained_reason").is_none());
}

#[cfg(unix)]
async fn check_rejected_start(
    app: &Router,
    pool: &sqlx::PgPool,
    handle: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    channel: u64,
) {
    use crate::services::turn_orchestrator::queued_head::v2_types::StartFailureKind;
    use crate::services::turn_orchestrator::test_support::queue_item;
    let id = 8_000_000_000_000_340_603_u64;
    let original = queue_item(channel, id, 1, 7, "rejected");
    let context = json!({"origin":"headless","source":crate::domain::agent_handoff::ROUTINE_SOURCE,
        "metadata":{"human_input":{"origin_id":"project-run:rejected"}}});
    handle
        .v2_admit_ticket_with_context(original, "rejected".into(), context)
        .await
        .unwrap();
    let kept = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let front = owner.front().ok_or("no front")?;
        owner.grant_front(&front)?;
        owner.claim_turn(id, &front).ok_or("no claim")?;
        let number = owner.claim_number();
        let kind = StartFailureKind::ProviderUnsupported;
        let members = std::slice::from_ref(&front.1);
        owner.start_failed(&front, number, members, kind, "fixture")
    });
    assert_eq!(kept.await.unwrap(), Some(true));
    let drain = crate::services::chat::queue::input_owner::notice::drain_synchronously_for_tests;
    assert_eq!(drain(pool, handle, "claude", channel).await, Ok(0));
    let uri = "/agents/owed-agent/input-result?origin_id=project-run:rejected";
    let (status, body) = local_get(app, uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["consumption"], "retained", "{body}");
    assert_eq!(body["retained_reason"], "start_rejected: fixture", "{body}");
    assert_eq!(body["terminal"], Value::Null, "{body}");
}

async fn commit_receipt(
    pool: &sqlx::PgPool,
    turn_id: &str,
    channel: &str,
    provider: &str,
    origin: &str,
    outcome: crate::db::turns::TerminalOutcome,
    agent_id: Option<&str>,
) {
    let ids = vec![origin.to_string()];
    let receipt = crate::db::turns::TurnReceipt {
        turn_id,
        channel_id: channel,
        agent_id,
        provider,
        session_key: None,
        started_at: None,
        consumed_origin_ids: &ids,
        outcome,
        confirmed_at: chrono::Utc::now(),
    };
    crate::db::turns::record_turn_receipt(pool, &receipt)
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn worker_without_gateway_receives_one_delegation_result_after_transfer_pg() {
    remote_delegation(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn delegation_card_cancels_only_the_remote_waiting_input_pg() {
    remote_delegation(true).await;
}

#[cfg(unix)]
#[tokio::test]
async fn routine_starts_on_standby_and_rejects_a_replaced_owner_pg() {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::state::test_rest;
    use crate::services::chat::{
        host_defer_gate::tests::map_channel,
        outbound::registry::new_registry,
        status::{HostedReadyChannel, claim_kinded, queue_texts},
    };
    use crate::services::routines::discord_port::{
        RoutineBotHttpPort, RoutineInputClaim, RoutineTurnStartRequest,
    };
    use crate::services::turn_orchestrator::ActiveTurnKind;

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let channel = 7340830;
    let _ready = HostedReadyChannel::claude(channel);
    let _rest = test_rest::recording_mock(900, channel).await;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let runtime = async || {
        let registry = new_registry();
        let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        shared
            .http
            .cached_bot_token
            .set("test-token".into())
            .unwrap();
        shared.settings.write().await.allowed_channel_ids = vec![channel];
        shared
            .restart
            .reconcile_done
            .store(true, std::sync::atomic::Ordering::Release);
        registry
            .register_worker("claude".into(), shared.clone())
            .await;
        map_channel(&shared, ChannelId::new(channel), "ask-cc").await;
        (registry, shared)
    };
    let (previous, _old) = runtime().await;
    let old = previous
        .input_target("claude", channel, false)
        .await
        .unwrap();
    let (current, shared) = runtime().await;
    let _busy = claim_kinded(&shared, channel, ActiveTurnKind::UserOrAgent).await;
    let request = || RoutineTurnStartRequest {
        admission: RoutineInputClaim::new(|| Box::pin(async { Ok(true) })),
        provider: "claude".into(),
        interrupt_policy: None,
        parent_channel_id: channel,
        channel_id: channel,
        prompt: "routine input".into(),
        origin_id: "routine:standby:1".into(),
    };
    let error = current
        .start_agent_turn(&old, request())
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("owner changed"), "{error}");
    assert!(queue_texts(&shared, channel).await.is_empty());
    let target = current
        .input_target("claude", channel, false)
        .await
        .unwrap();
    current.start_agent_turn(&target, request()).await.unwrap();
    assert_eq!(queue_texts(&shared, channel).await, ["routine input"]);
    let claude = crate::domain::provider::ProviderKind::Claude;
    crate::db::agents::channel_ai(&pool, channel, channel, &claude, None)
        .await
        .unwrap();
    shared.settings.write().await.allowed_channel_ids = vec![channel + 1];
    let chosen = current.input_target("claude", channel, false).await;
    assert!(
        chosen.is_ok(),
        "the chosen AI's only bot: {:?}",
        chosen.err()
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn routine_takes_custody_on_the_computer_that_runs_it_pg() {
    use crate::db::postgres::PooledAdvisoryLock;
    use crate::domain::ids::ChannelId;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::state::test_rest;
    use crate::services::chat::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::services::chat::{
        host_defer_gate::tests::map_channel,
        outbound::registry::new_registry,
        status::{HostedReadyChannel, claim_kinded},
    };
    use crate::services::cluster::intake_router_hook::owner_record::*;
    use crate::services::routines::discord_port::{
        RoutineBotHttpPort, RoutineInputClaim, RoutineTurnStartRequest, RoutineTurnStartStatus,
    };
    use crate::services::routines::store::{INPUT_LOCK, RoutineStore};
    use crate::services::session_host::thread_host::{self, Mode};
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    use crate::services::turn_orchestrator::ActiveTurnKind;
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let (channel, taken, other, parent) = (7_340_841, 7_340_842, 7_340_843, 7_340_844);
    let thread = 7_340_844_000_000_001u64;
    let _ready = HostedReadyChannel::claude_many(&[channel, taken]);
    for id in [channel, taken, parent, thread] {
        thread_host::saved_mode_for_test(id, Some(Mode::Tui));
    }
    let _core = crate::config::session_hosts::force_for_test(
        Some("mac-b"),
        &[
            (channel, "mac-a"),
            (taken, "mac-a"),
            (other, "mac-b"),
            (parent, "mac-a"),
        ],
    );
    let agent = |id: &str, channel: u64| {
        json!({"id": id, "name": id,
        "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}})
    };
    let config = serde_json::from_value(json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": "mac-b", "gateway_preferred_instance_id": "mac-a"},
        "agents": [agent("first", channel), agent("second", taken), agent("third", parent)],
        "tui_o": {"writer": {"channels": [channel, taken, parent]}}
    }))
    .unwrap();
    let _boot = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    let discord = MockDiscord::start_with(Arc::new(move |method, path| {
        let id = path.strip_prefix("/api/v10/channels/")?;
        let (kind, above) = if id == thread.to_string() {
            (11, Some(parent.to_string()))
        } else {
            (0, None)
        };
        Some(match id.split_once('/') {
            Some((room, _)) => (
                200,
                message_json(900, room.parse().ok()?, 1, "", "2026-12-05T14:08:00Z"),
            ),
            None if method.as_str() == "GET" => (
                200,
                json!({"id": id, "type": kind,
                "parent_id": above, "guild_id": "42", "name": "ask-cc"}),
            ),
            None => return None,
        })
    }))
    .await;
    let _rest = test_rest::install(discord.http.clone());
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(6).await;
    let registry = new_registry();
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    shared.settings.write().await.allowed_channel_ids = vec![channel, taken, parent];
    shared
        .restart
        .reconcile_done
        .store(true, std::sync::atomic::Ordering::Release);
    registry
        .register_worker("claude".into(), shared.clone())
        .await;
    let _busy = [
        claim_kinded(&shared, channel, ActiveTurnKind::UserOrAgent).await,
        claim_kinded(&shared, taken, ActiveTurnKind::UserOrAgent).await,
        claim_kinded(&shared, thread, ActiveTurnKind::UserOrAgent).await,
    ];
    let attempt = async |room: u64, channel: u64, live: bool| {
        if room == channel {
            map_channel(&shared, ChannelId::new(channel), "ask-cc").await;
        }
        let target = registry
            .input_target("claude", room, room != channel)
            .await
            .unwrap();
        let request = RoutineTurnStartRequest {
            admission: RoutineInputClaim::new(move || Box::pin(async move { Ok(live) })),
            provider: "claude".into(),
            interrupt_policy: None,
            parent_channel_id: room,
            channel_id: channel,
            prompt: "routine input".into(),
            origin_id: format!("routine:{channel}:once"),
        };
        registry
            .start_agent_turn(&target, request)
            .await
            .map(|started| started.status)
            .map_err(|error| error.to_string())
    };
    let start = async |room: u64, channel: u64| attempt(room, channel, true).await;
    let owners = async |channel: u64| -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT owner_instance_id, status FROM intake_session_owners
             WHERE provider='claude' AND raw_channel_id=$1",
        )
        .bind(channel.to_string())
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    start(channel, channel).await.unwrap();
    assert_eq!(owners(channel).await, [("mac-b".into(), "active".into())]);
    let error = attempt(parent, thread, false).await.unwrap_err();
    assert_eq!(error, "input claim is no longer live");
    assert!(owners(thread).await.is_empty());
    let status = start(parent, thread).await.unwrap();
    assert_eq!(status, RoutineTurnStartStatus::Accepted);
    assert_eq!(owners(thread).await, [("mac-b".into(), "active".into())]);
    let executor = || {
        let view = cutover::boot_snapshot()
            .unwrap()
            .execution_for(channel, "claude");
        view.and_then(|view| view.permit.ok())
            .map(|permit| permit.executor.clone())
    };
    assert_eq!(executor().as_deref(), Some("mac-b"));
    assert!(attempt(taken, taken, false).await.is_err());
    assert!(owners(taken).await.is_empty());
    {
        let routine_store = RoutineStore::new_with_timezone_and_checkpoint_limit(
            Arc::new(pool.clone()),
            "Asia/Seoul",
            64 * 1024,
        );
        let seed_run = async |routine_id: &str, run_id: &str| {
            sqlx::query(
                "INSERT INTO routines (id, script_ref, name, agent_id, status, in_flight_run_id)
                 VALUES ($1, 'brief.js', $1, 'second', 'enabled', $2)",
            )
            .bind(routine_id)
            .bind(run_id)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO routine_runs (id, routine_id, status, action, lease_expires_at)
                 VALUES ($1, $2, 'running', 'agent', NOW() + INTERVAL '10 minutes')",
            )
            .bind(run_id)
            .bind(routine_id)
            .execute(&pool)
            .await
            .unwrap();
        };
        let wait_lock = async |locktype: &'static str| {
            poll_within(
                async || {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS(
                             SELECT 1 FROM pg_locks l
                             JOIN pg_stat_activity a ON a.pid = l.pid
                             WHERE a.datname = current_database()
                               AND l.locktype = $1
                               AND NOT l.granted
                         )",
                    )
                    .bind(locktype)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                    if waiting {
                        Ok(())
                    } else {
                        Err(format!("waiting for {locktype} lock"))
                    }
                },
                WAIT_CAP,
                locktype,
            )
            .await
            .unwrap();
        };
        map_channel(&shared, ChannelId::new(taken), "ask-cc").await;
        let taken_target = registry.input_target("claude", taken, false).await.unwrap();
        let taken_request = |routine_id: &str, run_id: &str| RoutineTurnStartRequest {
            admission: RoutineInputClaim::routine(routine_store.clone(), run_id.to_owned()),
            provider: "claude".into(),
            interrupt_policy: None,
            parent_channel_id: taken,
            channel_id: taken,
            prompt: "routine input".into(),
            origin_id: format!("routine:{routine_id}:run:{run_id}"),
        };

        seed_run("taken-mid", "run-mid").await;
        let mid_req = taken_request("taken-mid", "run-mid");
        let hold = PooledAdvisoryLock::acquire(&pool, INPUT_LOCK, &mid_req.origin_id)
            .await
            .unwrap();
        let mut mid_start = registry.start_agent_turn(&taken_target, mid_req);
        let mid_done = tokio::select! {
            res = &mut mid_start => Some(res),
            _ = wait_lock("advisory") => None,
        };
        assert!(
            routine_store
                .pause_routine("taken-mid", Default::default())
                .await
                .unwrap()
        );
        hold.unlock().await.unwrap();
        let mid_result = match mid_done {
            Some(res) => res,
            None => await_within(mid_start, WAIT_CAP).await,
        }
        .map(|started| started.status);
        assert!(mid_result.is_err(), "{mid_result:?}");
        assert!(owners(taken).await.is_empty());

        seed_run("taken-pause", "run-pause").await;
        let mut pause_tx = pool.begin().await.unwrap();
        sqlx::query("UPDATE routines SET status = 'paused', pause_reason = 'manual' WHERE id = $1")
            .bind("taken-pause")
            .execute(&mut *pause_tx)
            .await
            .unwrap();
        let mut pause_start =
            registry.start_agent_turn(&taken_target, taken_request("taken-pause", "run-pause"));
        let pause_done = tokio::select! {
            res = &mut pause_start => Some(res),
            _ = wait_lock("transactionid") => None,
        };
        pause_tx.commit().await.unwrap();
        let pause_result = match pause_done {
            Some(res) => res,
            None => await_within(pause_start, WAIT_CAP).await,
        }
        .map(|started| started.status);
        assert!(pause_result.is_err(), "{pause_result:?}");
        assert!(owners(taken).await.is_empty());
    }

    let mut tx = pool.begin().await.unwrap();
    let identity = OwnerIdentity::new("claude", &taken.to_string());
    acquire_owner_in_tx(&mut tx, &identity, "mac-a")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(start(taken, taken).await.is_err());
    assert_eq!(owners(taken).await, [("mac-a".into(), "active".into())]);
    for id in [channel, taken, parent, thread] {
        thread_host::saved_mode_for_test(id, None);
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn remote_delegation(stop: bool) {
    use super::super::queued_inputs_api::{cancel_queued_inputs, control_automations, node_inputs};
    use crate::db::agents::insert_agent_channels_for_tests as bind;
    use crate::domain::ids::ChannelId;
    use crate::services::agents::delegation::{
        DelegationTerms, handoff_origin, record_target, wake_overdue_delegations as publish,
    };
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::state::test_rest;
    use crate::services::chat::{
        host_defer_gate::tests::map_channel,
        outbound::registry::new_registry,
        status::{HostedReadyChannel, claim_kinded, queue_texts},
    };
    use crate::services::cluster::{intake_router_hook::owner_record::*, node_registry};
    use crate::services::turn_orchestrator::ActiveTurnKind;

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let channel = 7_340_821;
    let _ready = HostedReadyChannel::claude(channel);
    let _rest = test_rest::recording_mock(900, channel).await;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let peer = db.connect_and_migrate().await;
    bind(&pool, "ask", Some("7340821"), None).await;
    bind(&pool, "work", None, Some("7340822")).await;
    let worker = Arc::new(new_registry());
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    shared.settings.write().await.allowed_channel_ids = vec![channel];
    worker
        .register_worker("claude".into(), shared.clone())
        .await;
    map_channel(&shared, ChannelId::new(channel), "ask-cc").await;
    let _busy = claim_kinded(&shared, channel, ActiveTurnKind::UserOrAgent).await;
    let identity = OwnerIdentity::new("claude", "7340821");
    let mut tx = pool.begin().await.unwrap();
    let acquired = acquire_owner_in_tx(&mut tx, &identity, "other")
        .await
        .unwrap();
    assert!(matches!(acquired, AcquireOutcome::AcquiredLocal { .. }));
    tx.commit().await.unwrap();
    let h = handoff_origin(&pool, "ask", "work", true, None, None, None)
        .await
        .unwrap();
    let mut terms = DelegationTerms {
        requester_agent: Some("ask".into()),
        requester_provider: "claude".into(),
        requester_channel: channel,
        ..Default::default()
    };
    let request = format!(
        "Check the release {}\nOther details",
        "한 턴 전체를 확인하는 시험입니다. ".repeat(200)
    );
    terms.set_request(&request, None);
    record_target(&pool, h.metadata.as_ref(), 7_340_822, &terms, None)
        .await
        .unwrap();
    let turn = "discord:7340822:88";
    let events = json!([
        {"kind":"assistant","content":"checking"}, {"kind":"assistant","content":"checked"},
        {"kind":"assistant","content":"report\nfirst result\nsecond result"},
        {"kind":"result","status":"success","content":"checking\n\nchecked\n\nreport\nfirst result\nsecond result"}
    ]);
    sqlx::query("INSERT INTO session_transcripts (turn_id,channel_id,provider,events_json) VALUES ($1,'7340822','codex',$2)")
        .bind(turn).bind(events).execute(&pool).await.unwrap();
    let origin = h.delegation.unwrap().origin.id();
    commit_receipt(
        &pool,
        turn,
        "7340822",
        "codex",
        &origin,
        crate::db::turns::TerminalOutcome::Completed,
        Some("work"),
    )
    .await;
    publish(&pool, Some(worker.as_ref())).await.unwrap();
    assert!(queue_texts(&shared, channel).await.is_empty());
    let mut tx = peer.begin().await.unwrap();
    let local = node_registry::resolve_self_instance_id_without_config();
    let moved = transfer_owner_in_tx(&mut tx, &identity, "other", 0, &local)
        .await
        .unwrap();
    assert!(matches!(moved, TransferOutcome::Transferred { .. }));
    tx.commit().await.unwrap();
    let offline = new_registry();
    publish(&peer, Some(&offline)).await.unwrap();
    publish(&pool, Some(&offline)).await.unwrap();
    assert!(queue_texts(&shared, channel).await.is_empty());
    let backed_off: bool = sqlx::query_scalar(
        "SELECT COALESCE((detail->>'wake_after')::bigint > extract(epoch FROM now()),false)
         FROM audit_logs WHERE entity_type='delegation_target' AND entity_id=$1",
    )
    .bind(&origin)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        backed_off,
        "two unavailable runtimes must defer the next wake"
    );
    publish(&pool, Some(worker.as_ref())).await.unwrap();
    assert!(queue_texts(&shared, channel).await.is_empty());
    let due = sqlx::query(
        "UPDATE audit_logs SET detail=detail || jsonb_build_object('wake_after',0)
         WHERE entity_type='delegation_target' AND entity_id=$1 AND detail ? 'wake_after'",
    )
    .bind(&origin)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(due.rows_affected(), 1);
    tokio::try_join!(
        publish(&peer, Some(worker.as_ref())),
        publish(&pool, Some(worker.as_ref()))
    )
    .unwrap();
    publish(&pool, Some(worker.as_ref())).await.unwrap();
    let queued = queue_texts(&shared, channel).await;
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(queued[0].contains("work") && queued[0].contains("Check the release"));
    assert!(queued[0].contains(&request));
    assert!(
        queued[0].contains("(success)") && queued[0].contains("first result\nsecond result"),
        "{queued:?}"
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _peer =
        crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(address);
    let url = format!("http://{address}");
    let mut config = crate::config::Config::default();
    config.cluster.nodes.insert(
        local.clone(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(url.clone()),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
            ..Default::default()
        },
    );
    sqlx::query("INSERT INTO worker_nodes(instance_id,status,capabilities,last_heartbeat_at) VALUES($1,'online',$2,NOW())")
        .bind(&local)
        .bind(json!({"session_forwarding":true,"agentdesk_api":{"base_url":url,"session_forwarding":true}}))
        .execute(&pool).await.unwrap();
    let broadcast_tx = crate::eventbus::new_broadcast();
    let receiver = AppState {
        config: Arc::new(config),
        pg_pool: Some(peer.clone()),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(worker),
        cluster_instance_id: Some(local),
    };
    use crate::services::chat::status::register_inject_runtime_for_provider;
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    let requester = Arc::new(new_registry());
    let codex = register_inject_runtime_for_provider(
        &requester,
        &[7_340_822],
        Some(pool.clone()),
        crate::domain::provider::ProviderKind::Codex,
    )
    .await;
    codex
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    let discord = discord_mock::DiscordMockState::new();
    discord.allow_guild_channel(channel, "ask-cc");
    discord.allow_guild_channel(7_340_822, "work-cdx");
    discord.add_thread(7_340_829, 7_340_822);
    let (proxy, _, mock) = discord_mock::start(discord.clone()).await;
    let _http = test_rest::install(Arc::new(
        poise::serenity_prelude::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    ));
    let gateway = AppState {
        pg_pool: Some(pool.clone()),
        cluster_instance_id: Some("other".into()),
        health_registry: Some(requester),
        ..receiver.clone()
    };
    let app = Router::new()
        .route("/api/automations/inputs", axum::routing::get(node_inputs))
        .route(
            "/api/channels/{id}/queued-inputs/cancel",
            axum::routing::post(cancel_queued_inputs),
        )
        .route(
            "/api/agents/{id}/handoff",
            axum::routing::post(
                |axum::extract::State(state): axum::extract::State<AppState>,
                 axum::extract::Path(agent): axum::extract::Path<String>,
                 headers: axum::http::HeaderMap,
                 axum::Json(mut work): axum::Json<Value>| async move {
                    work["body"]
                        .as_object_mut()
                        .unwrap()
                        .remove("routing_prompt");
                    let submit = async |payload: Value| {
                        Box::pin(super::super::agents::agent_handoff(
                            axum::extract::State(state.clone()),
                            axum::extract::Path(agent.clone()),
                            headers.clone(),
                            axum::Json(serde_json::from_value(payload).unwrap()),
                        ))
                        .await
                    };
                    let mut changed = work.clone();
                    changed["body"]["prompt"] = json!("changed in transit");
                    let (status, axum::Json(error)) = submit(changed).await;
                    assert_eq!(status, StatusCode::FORBIDDEN);
                    assert_eq!(error["error"], "invalid_handoff_approval");
                    let accepted = submit(work.clone()).await;
                    let (status, axum::Json(error)) = submit(work).await;
                    assert_eq!(status, StatusCode::FORBIDDEN);
                    assert_eq!(error["error"], "invalid_handoff_approval");
                    accepted
                },
            ),
        )
        .with_state(receiver);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let delegate = async |from: &str, origin: Option<&str>, prompt: &str| {
        let body = serde_json::from_value(json!({
            "from_agent_id":"work", "requester_channel_id":from, "delegation":origin.is_some(),
            "parent_turn_id":origin.map(|_| format!("discord:{from}:123")), "prompt":prompt, "origin_id":origin,
            "requester_key":origin.map(|_| "caller key"), "routing_prompt":"choose a worker"
        }))
        .unwrap();
        let (status, axum::Json(response)) = Box::pin(super::super::agents::agent_handoff(
            axum::extract::State(gateway.clone()),
            axum::extract::Path("ask".into()),
            Default::default(),
            axum::Json(body),
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert!(
            response["accept_card"]["message_id"].is_string(),
            "{response}"
        );
        response
    };
    let response = delegate("7340829", Some("reverse-7340821"), "reverse request").await;
    assert_eq!(response["origin_id"], "reverse-7340821");
    let direct = delegate("7340822", None, "another request").await;
    assert!(
        direct["origin_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("dlg:7340822:"))
    );
    if stop {
        use crate::services::agents::delegation::{
            Actor, Click, DelegationOrigin, click_reply, parse_click,
        };
        use crate::services::chat::local_api::with_scoped_for_tests;
        use adk_chat::services::chat::delegation_card::Loopback;
        let mut caller = gateway.clone();
        Arc::make_mut(&mut caller.config).cluster.enabled = true;
        let api = Router::new()
            .route(
                "/api/agents/{id}/handoff",
                axum::routing::post(super::super::agents::agent_handoff),
            )
            .route(
                "/api/automations/control",
                axum::routing::post(control_automations),
            )
            .layer(axum::Extension(
                crate::api_caller_observability::DashboardAction,
            ))
            .with_state(caller.clone());
        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = http.local_addr().unwrap().port();
        let control = tokio::spawn(async move { axum::serve(http, api).await.unwrap() });
        let origin = DelegationOrigin::parse(direct["origin_id"].as_str().unwrap()).unwrap();
        let (click, route) = parse_click(&Click::Stop.custom_id(&origin)).unwrap();
        let target = route.resolve(Some(&pool)).await.unwrap();
        let owner =
            Actor::for_card_click(None, Some(7), 7, 7_340_822, None).with_restart_permission(true);
        let press = || {
            with_scoped_for_tests(
                port,
                Some(pool.clone()),
                click_reply(&Loopback, click, &target, &owner),
            )
        };
        let before = queue_texts(&shared, channel).await;
        assert_eq!(
            before
                .iter()
                .filter(|s| s.contains("another request"))
                .count(),
            1
        );
        sqlx::query(
            "UPDATE discord_chat_cards SET expires_at=now()-interval '1 hour' WHERE card_token=$1",
        )
        .bind(origin.reference())
        .execute(&pool)
        .await
        .unwrap();
        crate::db::chat_cards::clear_finished_handoffs(&pool, None)
            .await
            .unwrap();
        let answer = press().await;
        assert!(answer.contains("시작 전에 취소"), "{answer}");
        let _ = press().await;
        assert!(!_busy.cancelled.load(std::sync::atomic::Ordering::SeqCst));
        let kept: Vec<_> = before
            .into_iter()
            .filter(|s| !s.contains("another request"))
            .collect();
        assert_eq!(queue_texts(&shared, channel).await, kept);
        let (status, axum::Json(reason)) = Box::pin(super::super::agents::agent_handoff(
            axum::extract::State(gateway.clone()),
            axum::extract::Path("ask".into()),
            Default::default(),
            axum::Json(
                serde_json::from_value(json!({
                    "from_agent_id":"work","requester_channel_id":"7340822",
                    "prompt":"  another request\r\n", "delegation":true
                }))
                .unwrap(),
            ),
        ))
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{reason}");
        assert!(reason.to_string().contains("사용자가 멈춘 일"), "{reason}");
        assert_eq!(queue_texts(&shared, channel).await, kept);
        let retained = |key: String| async {
            sqlx::query_scalar::<_, bool>(
                "SELECT snapshot ? 'handoff' FROM discord_chat_cards WHERE card_token=$1",
            )
            .bind(key)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        sqlx::query("UPDATE audit_logs SET detail=jsonb_set(detail,'{user_stopped_at}',to_jsonb(now()-interval '25 hours'))
            WHERE entity_type='delegation_target' AND entity_id=$1")
            .bind(origin.reference()).execute(&pool).await.unwrap();
        publish(&peer, None).await.unwrap();
        crate::db::chat_cards::clear_finished_handoffs(&peer, None)
            .await
            .unwrap();
        assert!(retained(origin.reference()).await);
        let restart = async |user: u64| {
            let actor = Actor::for_card_click(None, Some(7), user, 7_340_822, None)
                .with_restart_permission(true);
            with_scoped_for_tests(
                port,
                Some(peer.clone()),
                click_reply(&Loopback, Click::Restart, &target, &actor),
            )
            .await
        };
        let node = node_registry::resolve_self_instance_id_without_config();
        sqlx::query("UPDATE worker_nodes SET status='offline' WHERE instance_id=$1")
            .bind(&node)
            .execute(&peer)
            .await
            .unwrap();
        let offline = restart(7).await;
        assert!(offline.contains("맡은 컴퓨터"), "{offline}");
        assert!(retained(origin.reference()).await);
        assert_eq!(queue_texts(&shared, channel).await, kept);
        let attempt: String = sqlx::query_scalar(
            "SELECT snapshot#>>'{handoff,origin_id}' FROM discord_chat_cards WHERE card_token=$1",
        )
        .bind(origin.reference())
        .fetch_one(&peer)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE worker_nodes SET status='online',last_heartbeat_at=now() WHERE instance_id=$1",
        )
        .bind(&node)
        .execute(&peer)
        .await
        .unwrap();
        let (first, second) = tokio::join!(restart(7), restart(8));
        assert_eq!(
            [&first, &second]
                .iter()
                .filter(|r| r.contains("다시 맡겼어요"))
                .count(),
            1,
            "{first} / {second}"
        );
        assert_eq!(
            queue_texts(&shared, channel)
                .await
                .iter()
                .filter(|s| s.contains("another request"))
                .count(),
            1
        );
        assert!(!retained(origin.reference()).await);
        assert!(
            restart(7)
                .await
                .contains("다시 시작할 요청이 남아 있지 않아요")
        );
        let rows = crate::services::agents::delegation::delegation_rows(&pool, Some(&attempt))
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        sqlx::query(
            "UPDATE audit_logs SET detail=detail || jsonb_build_object('done',0,'phase','success')
            WHERE entity_type='delegation_target' AND entity_id=$1",
        )
        .bind(origin.reference())
        .execute(&peer)
        .await
        .unwrap();
        assert!(restart(7).await.contains("이미 끝난 위임"));
        sqlx::query(
            "DELETE FROM audit_logs WHERE entity_type='delegation_target' AND entity_id=$1",
        )
        .bind(origin.reference())
        .execute(&peer)
        .await
        .unwrap();
        assert!(restart(7).await.contains("원래 요청 기록이 없어"));
        let again = delegate("7340822", None, "next assignment").await;
        let newer = DelegationOrigin::parse(again["origin_id"].as_str().unwrap()).unwrap();
        let stopped = with_scoped_for_tests(
            port,
            Some(pool.clone()),
            click_reply(&Loopback, Click::Stop, &newer, &owner),
        )
        .await;
        assert!(stopped.contains("쉬어요"), "{stopped}");
        let until = crate::services::agents::delegation::delegation_rows(
            &pool,
            Some(again["origin_id"].as_str().unwrap()),
        )
        .await
        .unwrap()
        .into_iter()
        .find_map(|row| row.user_stopped_until)
        .unwrap();
        let after_stop = (until - chrono::Duration::hours(24)).timestamp_millis() + 1;
        let snowflake = ((after_stop - 1_420_070_400_000) as u64) << 22;
        assert!(
            adk_chat::services::chat::mailbox_try_start_turn_kinded(
                &codex,
                ChannelId::new(7_340_822),
                Arc::new(crate::services::provider::CancelToken::new()),
                crate::domain::ids::UserId::new(7),
                crate::domain::ids::MessageId::new(snowflake),
                ActiveTurnKind::UserOrAgent
            )
            .await
        );
        let resumed = delegate("7340822", None, "next assignment").await;
        assert_ne!(resumed["origin_id"], again["origin_id"]);
        assert!(!retained(newer.reference()).await);
        assert_eq!(
            queue_texts(&shared, channel)
                .await
                .iter()
                .filter(|s| s.contains("next assignment"))
                .count(),
            1
        );
        for (request, dashboard) in [("next assignment", true), ("machine stop", false)] {
            let response = if dashboard {
                resumed.clone()
            } else {
                delegate("7340822", None, request).await
            };
            let origin = response["origin_id"].as_str().unwrap();
            let (mut parts, _) = axum::http::Request::new(()).into_parts();
            if dashboard {
                parts
                    .extensions
                    .insert(crate::api_caller_observability::DashboardAction);
            }
            let (status, axum::Json(answer)) = control_automations(
                axum::extract::State(caller.clone()),
                parts,
                Ok(axum::Json(
                    serde_json::from_value(json!({
                        "action":"stop","scope":"item","id":format!("delegation:{origin}")
                    }))
                    .unwrap(),
                )),
            )
            .await
            .unwrap();
            assert!(status.is_success(), "{answer}");
            assert!(
                answer["results"].as_array().unwrap().iter().any(|row| {
                    row["id"] == format!("delegation:{origin}")
                        && row["result"] == "cancelled_before_start"
                }),
                "{answer}"
            );
            assert!(
                queue_texts(&shared, channel)
                    .await
                    .iter()
                    .all(|line| !line.contains(request))
            );
            let rows = crate::services::agents::delegation::delegation_rows(&pool, Some(origin))
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].user_stopped_until.is_some(), dashboard);
        }
        control.abort();
    }
    if !stop {
        use crate::services::cluster::attachment_transfer as files;
        let identity = files::AttachmentMessageIdentity {
            provider: "codex".into(),
            channel_id: "7340822".into(),
            user_msg_id: "90777".into(),
        };
        let entry = files::AttachmentEntryV1 {
            filename: "note.txt".into(),
            bytes: b"remote note".to_vec(),
            sha256: files::attachment_sha256_hex(b"remote note"),
        };
        let bundle = files::AttachmentBundleV1 {
            version: files::ATTACHMENT_BUNDLE_V1,
            identity: identity.clone(),
            source_attachment_count: 1,
            entries: vec![entry],
        };
        let bundle = files::validate_attachment_bundle_v1(bundle, &identity).unwrap();
        let reference = files::store::put_checked(&pool, &bundle).await.unwrap();
        use crate::services::chat::local_api::{HUMAN_PRESS, human_press};
        for pressed in [false, true] {
            let mut headers = axum::http::HeaderMap::new();
            if pressed {
                headers.insert(
                    HUMAN_PRESS,
                    human_press(chrono::Utc::now()).parse().unwrap(),
                );
            }
            let body = json!({
                "from_agent_id":"work", "requester_channel_id":"7340822", "delegation":true,
                "origin_id":"menu-90777",
                "resend":{"uploads":[reference.clone()],"prompt":"attached request"}
            });
            let (status, axum::Json(answer)) = Box::pin(super::super::agents::agent_handoff(
                axum::extract::State(gateway.clone()),
                axum::extract::Path("ask".into()),
                headers,
                axum::Json(serde_json::from_value(body).unwrap()),
            ))
            .await;
            let expected = if pressed { 200 } else { 400 };
            assert_eq!(status.as_u16(), expected, "{answer}");
        }
        let queued = queue_texts(&shared, channel).await;
        let attached: Vec<_> = queued
            .iter()
            .filter(|line| line.contains("attached request"))
            .collect();
        assert_eq!(attached.len(), 1, "{queued:?}");
        let (_, path) = attached[0].split_once(" → /").unwrap();
        let (path, _) = path.split_once(" (11 bytes)").unwrap();
        assert_eq!(std::fs::read(format!("/{path}")).unwrap(), b"remote note");
    }
    server.abort();
    mock.abort();
    let card = &response["accept_card"]["message_id"];
    assert_eq!(
        discord
            .channel_posts
            .lock()
            .unwrap()
            .iter()
            .filter(|(ch, text)| *ch == 7_340_829 && text.contains("**대기 중**"))
            .count(),
        1
    );
    let detail: Value = sqlx::query_scalar("SELECT detail FROM audit_logs WHERE entity_type='delegation_target' AND detail->>'original'='reverse-7340821' ORDER BY id LIMIT 1")
        .fetch_one(&pool).await.unwrap();
    assert!(response.get("requester_key").is_none(), "{response}");
    assert_eq!(
        detail["requester_key"],
        crate::services::agents::delegation::thread_worker::key_hash("caller key")
    );
    assert_eq!(&detail["card"]["id"], card);
    assert_eq!(detail["card"]["parent"], 7_340_822);
    assert_eq!(detail["parent_turn_id"], "discord:7340829:123");
    let queued = queue_texts(&shared, channel).await;
    assert_eq!(
        queued
            .iter()
            .filter(|line| line.contains("reverse request"))
            .count(),
        1,
        "{queued:?}"
    );
    peer.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_completed_agy_execution_reports_its_terminal_answer_pg() {
    use crate::db::turns::TerminalOutcome::{Cancelled, Completed, Empty, Failed};

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_340_811_u64;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('answer-agent', 'answer-agent', 'antigravity', $1)",
    )
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let app = Router::new().nest(
        "/api",
        router_with(crate::config::Config::default(), Some(pool.clone())),
    );
    let result = |text: &str| json!({"kind":"result", "status":"success", "content":text});
    let assistant = |text: &str| json!({"kind":"assistant", "content":text});
    let commentary = assistant("intermediate text never returned");
    let tool = json!({"kind":"tool_use", "tool_name":"Read"});
    let tool_error = json!({"kind":"error", "content":"Read failed"});
    let agy_answer = "The answer is 42.";
    let answer = "Actual final answer.";
    let no_reply = json!({"kind":"result", "status":"no_reply", "content":answer});
    let error = json!({"kind":"result", "status":"success", "is_error":true, "content":answer});
    let codex_final = format!("\n\n{answer}");
    let codex_done = format!("intermediate text never returned{codex_final}");
    let declared = json!({
        "status":"partial", "summary":"Draft ready",
        "artifacts":["report.txt"], "unresolved_items":["pending review"], "blocked":true,
        "next_human_action":"Approve the draft", "attempted_methods":["saved login"]
    })
    .to_string();
    let partial_only = r#"{"status":"partial","summary":"Not finished"}"#;
    let open_items = r#"{"status":"success","unresolved_items":["review"]}"#;
    let claude = |text, index| Some((text, "claude_terminal_result", "result_event_index", index));
    let agy = Some((agy_answer, "agy_terminal_result", "result_event_index", 1));
    let codex = Some((answer, "codex_terminal_message", "assistant_event_index", 2));
    let claude_reply = Some((
        answer,
        "claude_terminal_message",
        "assistant_event_index",
        2,
    ));
    let said = |text: &str| json!({"kind":"assistant", "status":"success", "content":text});
    #[rustfmt::skip]
    let cases = [
        ("claude-boundary", "claude", Completed, json!([commentary, tool, result(answer)]), claude(answer, 2), "success"),
        ("claude-without-result", "claude", Completed, json!([said("progress"), tool, said(answer)]), claude_reply, "success"),
        ("claude-cut-before-reply", "claude", Completed, json!([said("progress"), tool]), None, "partial"),
        ("claude-without-result-no-reply", "claude", Completed, json!([said("NO_REPLY")]), None, "partial"),
        ("codex-boundary", "codex", Completed, json!([commentary, tool, assistant(&codex_final), result(&codex_done)]), codex, "success"),
        ("codex-separated", "codex", Completed, json!([commentary, assistant("checking"), assistant(answer), result(&format!("intermediate text never returned\n\nchecking\n\n{answer}"))]), codex, "success"),
        ("agy-compatibility", "antigravity", Completed, json!([commentary, result(agy_answer)]), agy, "success"),
        ("archive-single", "antigravity", Completed, json!([commentary, result(agy_answer)]), agy, "success"),
        ("worker-declared-partial", "claude", Completed, json!([result(&declared)]), claude(&declared, 0), "partial"),
        ("worker-partial-alone", "claude", Completed, json!([result(partial_only)]), claude(partial_only, 0), "partial"),
        ("worker-unresolved-alone", "claude", Completed, json!([result(open_items)]), claude(open_items, 0), "partial"),
        ("failed", "claude", Failed, json!([result(&declared)]), None, "failed"),
        ("cancelled", "codex", Cancelled, json!([assistant(answer), result(answer)]), None, "cancelled"),
        ("empty", "antigravity", Empty, json!([result(answer)]), None, "partial"),
        ("no-reply-body", "claude", Completed, json!([result("NO_REPLY")]), None, "partial"),
        ("no-reply-status", "codex", Completed, json!([assistant(answer), no_reply]), None, "partial"),
        ("failed-event", "claude", Completed, json!([error]), None, "failed"),
        ("empty-body", "claude", Completed, json!([result("  ")]), None, "partial"),
        ("two-results", "codex", Completed, json!([assistant(answer), result(answer), result(answer)]), None, "partial"),
        ("post-terminal-assistant", "codex", Completed, json!([result(answer), assistant(answer)]), None, "partial"),
        ("foreign-transcript-channel", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("foreign-transcript-agent", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("foreign-transcript-provider", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("archive-duplicate", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("no-archive-fallback", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("live-wins", "claude", Completed, json!([result(answer)]), claude(answer, 0), "success"),
        ("no-record", "antigravity", Completed, json!([result(answer)]), None, "partial"),
        ("claude-tool-error", "claude", Completed, json!([commentary, tool, tool_error, result(answer)]), claude(answer, 3), "success"),
        ("codex-tool-error", "codex", Completed, json!([commentary, tool_error, assistant(&codex_final), result(&codex_done)]), codex, "success"),
        ("codex-error-after-commentary", "codex", Completed, json!([assistant(answer), tool_error, result(answer)]), None, "partial"),
        ("claude-error-after-result", "claude", Completed, json!([result(answer), tool_error]), None, "partial"),
        ("thread-claude", "claude", Completed, json!([commentary, tool, result(answer)]), claude(answer, 2), "success"),
        ("thread-codex", "codex", Completed, json!([commentary, tool, assistant(&codex_final), result(&codex_done)]), codex, "success"),
        ("thread-agy", "antigravity", Completed, json!([commentary, result(agy_answer)]), agy, "success"),
        ("thread-foreign-thread", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("thread-parent-transcript", "claude", Completed, json!([result(answer)]), None, "partial"),
    ];
    for (index, (origin, provider, outcome, events, expected, terminal_status)) in
        cases.into_iter().enumerate()
    {
        let thread = if origin.starts_with("thread-") {
            channel + 100
        } else {
            channel
        };
        let turn_id = format!("discord:{thread}:{}", index + 20);
        let uri = format!("/api/agents/answer-agent/input-result?origin_id={origin}");
        let mut stored_channel = thread;
        let mut stored_provider = provider;
        if matches!(
            origin,
            "foreign-transcript-channel" | "thread-foreign-thread"
        ) {
            stored_channel += 1;
        }
        if origin == "thread-parent-transcript" {
            stored_channel = channel;
        }
        if matches!(
            origin,
            "foreign-transcript-provider" | "no-archive-fallback"
        ) {
            stored_provider = "antigravity";
        }
        if !matches!(origin, "archive-duplicate" | "archive-single" | "no-record") {
            sqlx::query(
                "INSERT INTO session_transcripts (turn_id, channel_id, agent_id, provider, events_json)
                 VALUES ($1, $2, $5, $3, $4)",
            )
            .bind(&turn_id)
            .bind(stored_channel.to_string())
            .bind(stored_provider)
            .bind(&events)
            .bind(if origin == "foreign-transcript-agent" { "another-agent" } else { "answer-agent" })
            .execute(&pool)
            .await
            .unwrap();
        }
        let archive_ids: &[i64] = match origin {
            "archive-duplicate" => &[8_100_001, 8_100_002],
            "no-archive-fallback" => &[8_100_003],
            "archive-single" => &[8_100_004],
            "live-wins" => &[8_100_005],
            _ => &[],
        };
        for id in archive_ids {
            sqlx::query(
                "INSERT INTO session_transcripts_archive
                 (id, turn_id, channel_id, agent_id, provider, events_json)
                 VALUES ($1, $2, $3, 'answer-agent', $4, $5)",
            )
            .bind(*id)
            .bind(&turn_id)
            .bind(channel.to_string())
            .bind(provider)
            .bind(if origin == "live-wins" {
                json!([result("old archived body")])
            } else {
                events.clone()
            })
            .execute(&pool)
            .await
            .unwrap();
        }
        #[cfg(unix)]
        if origin == "agy-compatibility" {
            hold_recorded(channel, (index + 20) as u64, &[origin.to_string()]);
            let (status, body) = local_get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body.get("terminal"), Some(&Value::Null), "{body}");
        }
        let parent = channel.to_string();
        commit_receipt(
            &pool,
            &turn_id,
            &parent,
            provider,
            origin,
            outcome,
            Some("answer-agent"),
        )
        .await;
        let (status, body) = local_get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{origin}: {body}");
        let terminal = &body["terminal"];
        assert_eq!(terminal["outcome"], outcome.as_str(), "{origin}: {body}");
        if let Some((text, source, boundary_key, boundary_index)) = expected {
            assert_eq!(terminal["final_answer_text"], text, "{origin}: {body}");
            assert_eq!(terminal["final_answer_source"], source, "{origin}: {body}");
            let boundary = &terminal["final_answer_boundary"];
            assert_eq!(boundary["turn_id"], turn_id, "{origin}: {body}");
            assert_eq!(boundary[boundary_key], boundary_index, "{origin}: {body}");
            if matches!(
                origin,
                "codex-boundary" | "codex-tool-error" | "thread-codex"
            ) {
                assert_eq!(boundary["result_event_index"], 3, "{origin}: {body}");
            }
        } else {
            for field in [
                "final_answer_text",
                "final_answer_source",
                "final_answer_boundary",
            ] {
                assert_eq!(terminal.get(field), Some(&Value::Null), "{origin}: {body}");
            }
        }
        assert_eq!(terminal["status"], terminal_status, "{origin}: {body}");
        let (summary, artifacts, unresolved, blocked, next) = match origin {
            "worker-declared-partial" | "failed" => (
                Some("Draft ready"),
                json!(["report.txt"]),
                json!(["pending review"]),
                Some(true),
                Some("Approve the draft"),
            ),
            "worker-partial-alone" => (Some("Not finished"), json!([]), json!([]), None, None),
            "worker-unresolved-alone" => (None, json!([]), json!(["review"]), None, None),
            _ => (
                expected.map(|(text, ..)| text),
                json!([]),
                json!([]),
                None,
                None,
            ),
        };
        for (field, value) in [
            ("summary", json!(summary)),
            ("artifacts", artifacts),
            ("unresolved_items", unresolved),
            ("blocked", json!(blocked)),
            ("next_human_action", json!(next)),
        ] {
            assert_eq!(terminal.get(field), Some(&value), "{origin}: {body}");
        }
        assert_eq!(
            terminal["answer_absence_reason"].is_null(),
            expected.is_some(),
            "{origin}: {body}"
        );
        if origin == "failed-event" {
            assert_eq!(terminal["answer_absence_reason"], "error_result_event");
        }
        let methods = terminal["attempted_methods"].as_array().unwrap();
        assert_eq!(methods.len(), usize::from(summary == Some("Draft ready")));
    }

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn completed_transcript_token_usage_matches_agent_and_card_routes_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(
        "INSERT INTO agents (id, name) VALUES ('usage-agent', 'Usage agent');
         INSERT INTO turns (turn_id, channel_id, started_at, finished_at,
                            terminal_outcome, terminal_confirmed_at, input_tokens, output_tokens,
                            cache_create_tokens, cache_read_tokens)
         VALUES ('measured', '42', NOW(), NOW(), 'completed', NOW(), 1234, 56, 234, 345),
                ('partial', '42', NOW(), NOW(), 'completed', NOW(), DEFAULT, 12, DEFAULT, 456),
                ('unmeasured', '42', NOW(), NOW(), 'completed', NOW(), DEFAULT, DEFAULT, DEFAULT, DEFAULT);
         INSERT INTO session_transcripts (id, turn_id, agent_id,
                                          user_message, assistant_message, events_json)
         SELECT id, turn_id, 'usage-agent', 'question', 'answer',
                '[{\"kind\":\"result\",\"content\":\"answer\",\"status\":\"success\"}]'::jsonb
         FROM (VALUES (4, 'measured'), (3, 'partial'), (2, 'unmeasured'), (1, 'legacy'))
              AS fixture(id, turn_id)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let app = Router::new().nest(
        "/api",
        router_with(crate::config::Config::default(), Some(pool.clone())),
    );

    let uri = "/api/agents/usage-agent/transcripts";
    let (status, body) = local_get(&app, uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    let transcripts = body["transcripts"].as_array().unwrap();
    let expected = [
        ("measured", [Some(1234), Some(56), Some(234), Some(345)]),
        ("partial", [None, Some(12), None, Some(456)]),
        ("unmeasured", [None; 4]),
        ("legacy", [None; 4]),
    ];
    assert_eq!(transcripts.len(), expected.len(), "{uri}: {body}");
    for (row, (turn_id, counts)) in transcripts.iter().zip(expected) {
        assert_eq!(row["turn_id"], turn_id, "{uri}");
        for (field, count) in [
            "input_tokens",
            "output_tokens",
            "cache_create_tokens",
            "cache_read_tokens",
        ]
        .into_iter()
        .zip(counts)
        {
            assert_eq!(
                row.get(field),
                count.map(|value| json!(value)).as_ref(),
                "{uri}: {row}"
            );
        }
        assert_eq!(row["user_message"], "question", "{uri}: {row}");
        assert_eq!(row["assistant_message"], "answer", "{uri}: {row}");
        assert_eq!(
            row["events"],
            json!([{"kind": "result", "content": "answer", "status": "success"}]),
            "{uri}: {row}"
        );
    }

    for key in ["model", "cost_usd", "parent_turn_id", "child_turn_ids"] {
        assert!(transcripts[3].get(key).is_none(), "{key}: {body}");
    }

    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::services::agents::delegation::{DelegationTerms, handoff_origin, record_target};
    use crate::services::agents::input_result::metadata_receipt_origins;

    sqlx::raw_sql(
        r#"UPDATE agents SET discord_channel_cc = '41' WHERE id = 'usage-agent';
           INSERT INTO agents (id, name, discord_channel_cc) VALUES ('worker', 'Worker', '42');
           UPDATE turns SET agent_id = 'usage-agent', channel_id = '41' WHERE turn_id = 'measured';
           UPDATE turns SET agent_id = 'worker' WHERE turn_id = 'partial';
           UPDATE session_transcripts SET channel_id = '41',
                events_json = '[{"kind":"assistant","model":"claude-sonnet"},
                                {"kind":"tool_use","span_id":"s1","exec_ms":420,"tokens":12,
                                 "queued_ms":0,"waiting_ms":40},
                                {"kind":"assistant","parent_span_id":"s1","model":"child-model"},
                                {"kind":"result","cost_usd":0.0125}]'
           WHERE turn_id = 'measured';
           UPDATE session_transcripts SET agent_id = 'worker', channel_id = '42',
                events_json = '[{"kind":"assistant","model":"first"},
                                {"kind":"result","model":"second","cost_usd":-1,"tokens":-2}]'
           WHERE turn_id = 'partial';
           INSERT INTO session_transcripts (id, turn_id, agent_id) VALUES (5, 'foreign', 'elsewhere')"#,
    )
    .execute(&pool)
    .await
    .unwrap();
    let delegation = handoff_origin(&pool, "usage-agent", "worker", true, None, None, None)
        .await
        .unwrap();
    let registry = crate::services::chat::outbound::registry::new_registry();
    let parent = async |requested| {
        super::super::agents_turn_target::handoff_parent_turn_id(
            &pool,
            &registry,
            delegation.requester_bindings.as_ref(),
            "usage-agent",
            requested,
        )
        .await
    };
    for invalid in [None, Some(" "), Some("partial"), Some("discord:42:5")] {
        assert!(parent(invalid).await.is_none());
    }
    let parent_id = parent(Some(" measured ")).await;
    let metadata = delegation.metadata.as_ref();
    let terms = DelegationTerms::default().with_parent(parent_id.as_deref());
    record_target(&pool, metadata, 42, &terms, None)
        .await
        .unwrap();
    let origins = metadata_receipt_origins(metadata).collect::<Vec<_>>();
    let receipt = TurnReceipt {
        turn_id: "partial",
        channel_id: "42",
        agent_id: Some("worker"),
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &origins,
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &receipt).await.unwrap();
    let unrelated = TurnReceipt {
        turn_id: "foreign",
        channel_id: "43",
        agent_id: Some("elsewhere"),
        ..receipt
    };
    record_turn_receipt(&pool, &unrelated).await.unwrap();
    let (status, page) = local_get(&app, &format!("{uri}?limit=1")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let parent = &page["transcripts"][0];
    assert_eq!(parent["turn_id"], "measured");
    assert_eq!(parent["child_turn_ids"], json!(["partial"]));
    assert_eq!(parent["model"], "claude-sonnet");
    assert_eq!(parent["cost_usd"], json!(0.0125));
    assert_eq!(parent["input_tokens"], 1234);
    assert_eq!(
        parent["events"][1],
        json!({
            "kind":"tool_use","span_id":"s1","exec_ms":420,"tokens":12,"queued_ms":0,"waiting_ms":40
        })
    );
    assert!(parent["events"][0].get("model").is_none());
    assert!(parent["events"][3].get("cost_usd").is_none());
    let (status, body) = local_get(&app, "/api/agents/worker/transcripts").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["transcripts"].as_array().unwrap().len(), 1);
    let child = &body["transcripts"][0];
    assert_eq!(child["turn_id"], "partial");
    assert_eq!(child["parent_turn_id"], "measured");
    assert!(child.get("model").is_none());
    assert!(child.get("cost_usd").is_none());
    assert!(child["events"][1].get("tokens").is_none());
    assert!(child.get("child_turn_ids").is_none());

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn transcripts_say_where_each_turn_started_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let kept = "0f6c2b9e-6a53-4c0f-9d1e-3b8a7c5d2e10";
    let gone = "1a7d3caf-7b64-4d10-8e2f-4c9b8d6e3f21";
    sqlx::query("INSERT INTO agents (id, name) VALUES ('origin-agent', 'Origin agent')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO routines (id, agent_id, script_ref, name, status)
         VALUES ($1, 'origin-agent', 's', '아침 점검', 'enabled'),
                ($2, 'origin-agent', 's', '지운 점검', 'detached'),
                ('kept', 'origin-agent', 's', '다른 점검', 'enabled')",
    )
    .bind(kept)
    .bind(gone)
    .execute(&pool)
    .await
    .unwrap();
    let decision = "decision:7b0c8a52-3f0e-4c57-9a4e-0d0a5b6c7d8e";
    let reference = format!("dlg:ref:{}", "a".repeat(64));
    let ran = |routine: &str| format!("routine:{routine}:run:2b8e4db0-8c75-4e21-9f30-5dac9e7f4a32");
    let mut tx = pool.begin().await.unwrap();
    crate::db::postgres::shared_config::Setting("routine-display", kept)
        .put_or_merge(&mut *tx, None, serde_json::json!({"name": "소식 확인"}))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let named = (Some("routine"), Some("소식 확인"));
    let unnamed = (Some("routine"), None);
    let agent = (Some("agent"), None);
    let decided = (Some("decision"), None);
    let person = (Some("human"), None);
    let unknown = (None, None);
    let places = [
        ("claude", "51", None),
        ("codex", "52", None),
        ("antigravity", "53", None),
        ("claude", "54", Some("55")),
    ];
    let app = Router::new().nest(
        "/api",
        router_with(crate::config::Config::default(), Some(pool.clone())),
    );
    let uri = "/api/agents/origin-agent/transcripts";
    for (provider, channel, thread) in places {
        let place = thread.unwrap_or(channel);
        let turn = |id: u64| format!("discord:{place}:{id}");
        let wrote = |id: u64| format!("dlg:{}#human", turn(id));
        let arrived = |id: u64| format!("dlg:{}#delivered", turn(id));
        #[rustfmt::skip]
        let cases = [
            (1, vec![wrote(1), arrived(1)], None, person),
            (2, vec!["G-phone".into(), wrote(2)], None, person),
            (3, vec![], Some(kept), named),
            (4, vec![ran(kept)], None, named),
            (5, vec![ran(gone)], Some(gone), unnamed),
            (6, vec!["G-delegated".into(), reference.clone()], None, agent),
            (7, vec!["dlg:42:0123456789abcdef:origin-agent".into()], None, agent),
            (8, vec!["dlg-wake:5f".into()], None, agent),
            (9, vec![decision.into()], None, decided),
            (10, vec![], None, unknown),
            (11, vec![arrived(11), decision.into()], None, unknown),
            (12, vec!["G-script".into()], None, unknown),
            (13, vec![wrote(13), arrived(13), ran(kept)], None, person),
            (14, vec![ran(kept), decision.into()], Some(kept), named),
            (15, vec![ran(kept), decision.into()], None, unknown),
            (16, vec![ran(kept), wrote(1), arrived(1)], None, named),
            (17, vec!["G-archived".into(), reference.clone()], None, agent),
            (18, vec!["routine:kept".into()], None, unknown),
            (19, vec!["decision-result:import".into()], None, unknown),
            (20, vec![format!("decision-result:{kept}")], None, decided),
            (21, vec![format!("routine:{kept}:once")], None, named),
            (22, vec![format!("routine:{kept}:seq:3")], None, named),
            (23, vec!["routine:kept".into()], Some(kept), named),
            (24, vec!["routine:kept".into(), ran(kept)], None, named),
            (25, vec![format!("routine:{kept}")], None, unknown),
            (26, vec![format!("routine:{kept}:run:nightly")], None, unknown),
            (27, vec!["routine:kept:once".into()], None, unknown),
            (28, vec![ran(kept) + ":again"], None, unknown),
        ];
        for (id, origins, run, _) in &cases {
            let receipt = crate::db::turns::TurnReceipt {
                turn_id: &turn(*id),
                channel_id: channel,
                agent_id: Some("origin-agent"),
                provider,
                session_key: None,
                started_at: None,
                consumed_origin_ids: origins,
                outcome: crate::db::turns::TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            };
            if *id != 10 {
                crate::db::turns::record_turn_receipt(&pool, &receipt)
                    .await
                    .unwrap();
            }
            sqlx::query(
                "INSERT INTO session_transcripts
                     (turn_id, channel_id, agent_id, provider, user_message, assistant_message)
                 VALUES ($1, $2, 'origin-agent', $3, '예약 작업이에요', 'answer')",
            )
            .bind(turn(*id))
            .bind(place)
            .bind(provider)
            .execute(&pool)
            .await
            .unwrap();
            if let Some(routine) = run {
                sqlx::query(
                    "INSERT INTO routine_runs (id, routine_id, status, action, turn_id)
                     VALUES ($1, $2, 'succeeded', 'agent', $1)",
                )
                .bind(turn(*id))
                .bind(routine)
                .execute(&pool)
                .await
                .unwrap();
            }
        }
        let moved = sqlx::query(
            "WITH old AS (DELETE FROM turns WHERE turn_id = $1 RETURNING *)
             INSERT INTO turns_archive (turn_id, channel_id, agent_id, started_at, finished_at, consumed_origin_ids)
             SELECT turn_id, channel_id, agent_id, started_at, finished_at, consumed_origin_ids FROM old",
        )
        .bind(turn(17))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(moved.rows_affected(), 1);
        for query in ["", "&events=summary"] {
            let (status, body) =
                local_get(&app, &format!("{uri}?limit=50&channel_id={place}{query}")).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let rows = body["transcripts"].as_array().unwrap();
            assert_eq!(rows.len(), cases.len(), "{provider}: {body}");
            for (id, origins, _, expected) in &cases {
                let row = rows.iter().find(|row| row["turn_id"] == turn(*id)).unwrap();
                let found = (row["origin"].as_str(), row["routine_name"].as_str());
                assert_eq!(found, *expected, "{provider} {place} {query} {origins:?}");
            }
        }
        for (id, origins, _, expected) in &cases {
            let (status, row) = local_get(&app, &format!("{uri}/{}", turn(*id))).await;
            assert_eq!(status, StatusCode::OK, "{row}");
            let found = (row["origin"].as_str(), row["routine_name"].as_str());
            assert_eq!(found, *expected, "{provider} {place} detail {origins:?}");
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn agent_transcripts_search_matches_literal_text_across_owned_channels_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(
        "INSERT INTO agents (id, name) VALUES ('searcher', 'Searcher'), ('other', 'Other');
         INSERT INTO sessions (session_key, agent_id) VALUES ('search-session', 'searcher');
         INSERT INTO session_transcripts (id, turn_id, channel_id, agent_id, session_key, user_message, assistant_message)
         VALUES (1, 'user-hit', '41', 'searcher', NULL, 'prefix Needle%_ suffix', ''),
                (2, 'answer-hit', '42', NULL, 'search-session', '', 'prefix NEEDLE%_ suffix'),
                (3, 'underscore', '42', 'searcher', NULL, 'needleX_', ''),
                (4, 'percent', '42', 'searcher', NULL, '', 'needle%X'),
                (5, 'foreign', '41', 'other', 'search-session', 'needle%_', '')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut config = crate::config::Config::default();
    config.discord.guild_id = Some("7".into());
    let app = Router::new().nest("/api", router_with(config, Some(pool.clone())));
    let uri = "/api/agents/searcher/transcripts";
    let cases: &[(&str, &[&str])] = &[
        ("q=%20eEdLe%25_%20", &["answer-hit", "user-hit"]),
        ("q=%25", &["percent", "answer-hit", "user-hit"]),
        ("q=_", &["underscore", "answer-hit", "user-hit"]),
        ("q=%25_&channel_id=41", &["user-hit"]),
        ("q=%25_&limit=1", &["answer-hit"]),
        ("q=absent", &[]),
    ];
    for &(query, expected) in cases {
        let (status, body) = local_get(&app, &format!("{uri}?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        let ids: Vec<_> = body["transcripts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["turn_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.as_slice(), expected, "{query}");
    }
    sqlx::raw_sql(
        "UPDATE session_transcripts SET created_at = NOW() - (5 - id) * INTERVAL '2 days';
         UPDATE session_transcripts SET turn_id = 'discord:42:77' WHERE id = 3;
         UPDATE session_transcripts SET turn_id = 'discord:42:16786725876090440485' WHERE id = 4;
         INSERT INTO session_transcripts (id, turn_id, agent_id, user_message, created_at)
         VALUES (6, 'expired', 'other', 'needle%_', NOW() - INTERVAL '91 days')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let all = "/api/transcripts";
    let (status, body) = local_get(&app, all).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, first) = local_get(&app, &format!("{all}?q=NEEDLE%25_&limit=2")).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let turns = |body: &Value| -> Vec<String> {
        let rows = body["results"].as_array().unwrap();
        rows.iter()
            .map(|row| row["turn_id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(turns(&first), ["foreign", "answer-hit"]);
    let hit = &first["results"][1];
    assert_eq!(
        (&hit["agent_id"], &hit["match_start"], &hit["match_length"]),
        (&json!("searcher"), &json!(8), &json!(8))
    );
    let next = first["next_before"].as_str().unwrap();
    let (_, rest) = local_get(&app, &format!("{all}?q=NEEDLE%25_&before={next}")).await;
    assert_eq!(turns(&rest), ["user-hit"]);
    assert_eq!(rest["next_before"], Value::Null);
    let (_, one) = local_get(&app, &format!("{all}?q=needle&agent_id=other")).await;
    assert_eq!(turns(&one), ["foreign"]);
    let (_, full) = local_get(&app, &format!("{all}?q=needle&agent_id=other&limit=1")).await;
    assert_eq!(turns(&full), ["foreign"]);
    assert!(full["next_before"].is_string());
    let searched_to = full["searched_to"].as_str().unwrap();
    let searched_to = chrono::DateTime::parse_from_rfc3339(searched_to).unwrap();
    assert!(chrono::Utc::now() - searched_to.to_utc() < chrono::Duration::days(30));
    sqlx::raw_sql(
        "INSERT INTO session_transcripts (id, turn_id, agent_id, user_message, created_at)
         SELECT 6 + n, 'midnight-' || n, 'other', repeat('가', 60) || repeat('긴', 121),
                date_trunc('day', NOW() AT TIME ZONE 'Asia/Seoul' - INTERVAL '7 days')
                    AT TIME ZONE 'Asia/Seoul'
           FROM generate_series(1, 2) n",
    )
    .execute(&pool)
    .await
    .unwrap();
    let seoul_now = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Seoul);
    let day = (seoul_now - chrono::Duration::days(7)).date_naive();
    let long = "%EA%B8%B4".repeat(121);
    let (_, late) = local_get(&app, &format!("{all}?q={long}&from={day}&limit=1")).await;
    assert_eq!(turns(&late), ["midnight-2"]);
    let hit = &late["results"][0];
    assert_eq!(
        (&hit["match_start"], &hit["match_length"]),
        (&json!(39), &json!(121))
    );
    assert!(
        hit["sentence"]
            .as_str()
            .unwrap()
            .ends_with(&"긴".repeat(121))
    );
    let next = late["next_before"].as_str().unwrap();
    let again = format!("{all}?q={long}&from={day}&limit=1&before={next}");
    let (_, last) = local_get(&app, &again).await;
    assert_eq!(turns(&last), ["midnight-1"]);
    let day = (chrono::Utc::now() - chrono::Duration::days(4)).date_naive();
    let (_, recent) = local_get(&app, &format!("{all}?q=n&from={day}&agent_id=searcher")).await;
    assert_eq!(
        turns(&recent),
        ["discord:42:16786725876090440485", "discord:42:77"]
    );
    assert_eq!(recent["results"][0]["discord_url"], Value::Null);
    assert_eq!(
        recent["results"][1]["discord_url"],
        "https://discord.com/channels/7/42/77"
    );
    let opened = recent["results"][1]["open_before"].as_str().unwrap();
    let (_, page) = local_get(&app, &format!("{uri}?before={opened}&limit=1")).await;
    assert_eq!(page["transcripts"][0]["turn_id"], "discord:42:77");
    let default = local_get(&app, uri).await;
    assert_eq!(default.0, StatusCode::OK);
    assert_eq!(default.1["transcripts"].as_array().unwrap().len(), 4);
    for query in ["q=", "q=%20%09"] {
        assert_eq!(local_get(&app, &format!("{uri}?{query}")).await, default);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn agent_transcripts_cursor_channel_summary_detail_and_etag_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(
        r#"INSERT INTO agents (id, name) VALUES ('page-agent', 'Page'), (' page-agent ', 'Padded'), ('foreign-agent', 'Foreign');
           INSERT INTO sessions (session_key, agent_id)
           VALUES ('page-session', 'page-agent'), ('foreign-session', 'foreign-agent'),
                  ('codex/hash123/test:AgentDesk-codex-page-fallback', NULL);
           INSERT INTO task_dispatches (id, to_agent_id)
           VALUES ('page-dispatch', 'page-agent'), ('foreign-dispatch', 'foreign-agent');
           INSERT INTO session_transcripts
               (id, turn_id, channel_id, agent_id, session_key, dispatch_id,
                provider, user_message, assistant_message, created_at)
           SELECT n, 'turn-' || n,
                  CASE n WHEN 22 THEN '43' WHEN 21 THEN '9991000001016301' WHEN 20 THEN '44' ELSE '42' END,
                  CASE n WHEN 23 THEN ' page-agent ' WHEN 22 THEN ' ' WHEN 21 THEN NULL
                         ELSE 'page-agent' END,
                  CASE n WHEN 23 THEN 'foreign-session' WHEN 22 THEN 'page-session'
                         WHEN 21 THEN 'codex/hash123/test:AgentDesk-codex-page-fallback' END,
                  CASE n WHEN 22 THEN 'foreign-dispatch' WHEN 21 THEN 'page-dispatch' END,
                  'claude', 'question', 'answer',
                  date_trunc('second', NOW()) - interval '10 minutes' + (n / 4) * interval '1 microsecond'
             FROM generate_series(1, 23) AS seq(n);
           INSERT INTO session_transcripts (id, turn_id, channel_id, agent_id, session_key, dispatch_id)
           VALUES (24, 'foreign-direct', '42', 'foreign-agent', 'page-session', 'page-dispatch'),
                  (25, 'foreign-session-turn', '42', ' ', 'foreign-session', 'page-dispatch'),
                  (26, 'foreign-dispatch-turn', '42', NULL, NULL, 'foreign-dispatch');
           INSERT INTO turns (turn_id, agent_id, channel_id, thread_id, thread_title,
                              started_at, finished_at, terminal_outcome, terminal_confirmed_at)
           VALUES ('turn-22', 'page-agent', '42', '43', 'A thread', NOW(), NOW(), 'completed', NOW());
           UPDATE session_transcripts SET events_json = '[
               {"kind":"assistant","model":"claude-sonnet"},
               {"kind":"tool_use","model":"claude-sonnet","content":"tool-input-fixture"},
               {"kind":"tool_result","content":"tool-output-fixture","is_error":true},
               {"kind":"thinking","content":"reasoning-fixture"},
               {"kind":"error","is_error":true,"model":"claude-sonnet","cost_usd":0.125},
               {"kind":"assistant","parent_span_id":"s1","model":"child-model"},
               {"kind":"result","model":"claude-sonnet","cost_usd":0.125},
               {"kind":"result","cost_usd":-1},
               {"kind":"assistant","model":"not valid"},
               "non-object"
           ]'::jsonb WHERE turn_id = 'turn-23';
           UPDATE session_transcripts SET events_json = '[
               {"kind":"assistant","model":"first"},
               {"kind":"result","model":"second","cost_usd":0.25},
               {"kind":"error","cost_usd":0.5}
           ]'::jsonb WHERE turn_id = 'turn-22';
           UPDATE session_transcripts SET events_json = '{}'::jsonb WHERE turn_id = 'turn-21'"#,
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(json!([{
        "id": "page-agent", "name": "Page", "channels": {
            "claude": {"id": "42", "name": "Configured channel"}
        }
    }]))
    .unwrap();
    adk_chat::services::chat::session_runtime::remember_thread_parent_for_tests(
        crate::domain::ids::ChannelId::new(9_991_000_001_016_301),
        crate::domain::ids::ChannelId::new(42),
    );
    let app = Router::new().nest("/api", router_with(config, Some(pool.clone())));
    let uri = "/api/agents/page-agent/transcripts";
    let turn_ids = |page: &Value| {
        page["transcripts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["turn_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };

    let (status, first) = local_get(&app, &format!("{uri}?limit=10")).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let mut actual = turn_ids(&first);
    let expected: Vec<_> = (1..=23).rev().map(|n| format!("turn-{n}")).collect();
    assert_eq!(actual, expected[..10]);
    let mut cursor = first["next_before"].as_str().unwrap().to_owned();
    let first_cursor = cursor.clone();
    let (status, default_page) = local_get(&app, uri).await;
    assert_eq!(status, StatusCode::OK, "{default_page}");
    let (status, explicit_page) = local_get(&app, &format!("{uri}?events=full&limit=8")).await;
    assert_eq!(status, StatusCode::OK, "{explicit_page}");
    assert_eq!(default_page, explicit_page);
    assert_eq!(turn_ids(&default_page), expected[..8]);
    let mut legacy = default_page.clone();
    legacy.as_object_mut().unwrap().remove("next_before");
    assert_eq!(
        legacy,
        json!({"agent_id": "page-agent", "transcripts": first["transcripts"].as_array().unwrap()[..8]}),
    );
    let created_at: String =
        sqlx::query_scalar("SELECT to_char(created_at, 'YYYY-MM-DD HH24:MI:SS') FROM session_transcripts WHERE id = 23")
            .fetch_one(&pool).await.unwrap();
    assert_eq!(
        legacy["transcripts"][0],
        json!({
            "id":23, "turn_id":"turn-23", "session_key":"foreign-session", "channel_id":"42",
            "agent_id":" page-agent ", "provider":"claude", "dispatch_id":null,
            "kanban_card_id":null, "dispatch_title":null, "card_title":null,
            "github_issue_number":null, "user_message":"question", "assistant_message":"answer",
            "model":"claude-sonnet", "cost_usd":0.125, "duration_ms":null, "created_at":created_at,
            "events":[
                {"kind":"assistant"},
                {"kind":"tool_use","content":"tool-input-fixture"},
                {"kind":"tool_result","content":"tool-output-fixture","is_error":true},
                {"kind":"thinking","content":"reasoning-fixture"},
                {"kind":"error","is_error":true},
                {"kind":"assistant","parent_span_id":"s1"},
                {"kind":"result"}, {"kind":"result"}, {"kind":"assistant"}
            ]
        })
    );
    let request = async |path: &str, tag: Option<&str>| {
        let mut req = Request::builder().uri(path).extension(ConnectInfo(
            "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
        ));
        if let Some(tag) = tag {
            req = req.header("if-none-match", tag);
        }
        let response = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, headers, bytes)
    };
    let summary_uri = format!("{uri}?limit=10&events=summary");
    let detail_uri = format!("{uri}/turn-23");
    let mut list_etag = String::new();
    for path in [&summary_uri, &detail_uri] {
        let (status, headers, _) = request(path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let etag = headers["etag"].to_str().unwrap();
        assert!(!etag.is_empty());
        assert_eq!(headers["cache-control"], "no-cache");
        let (status, cached_headers, bytes) = request(path, Some(etag)).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED, "{path}");
        assert_eq!(cached_headers["etag"], etag);
        assert_eq!(cached_headers["cache-control"], "no-cache");
        assert!(bytes.is_empty());
        if path == &summary_uri {
            list_etag = etag.to_owned();
        }
    }

    sqlx::query(
        "INSERT INTO session_transcripts(id, turn_id, channel_id, agent_id)
         VALUES(27, 'newer-turn', '42', 'page-agent')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for count in [5, 5, 3] {
        let (status, page) = local_get(&app, &format!("{uri}?limit=5&before={cursor}")).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let ids = turn_ids(&page);
        assert_eq!(ids.len(), count);
        actual.extend(ids);
        if count == 3 {
            assert_eq!(page.get("next_before"), Some(&Value::Null));
        } else {
            cursor = page["next_before"].as_str().unwrap().to_owned();
        }
    }
    assert_eq!(actual, expected);
    let (status, refreshed_headers, _) = request(&summary_uri, Some(&list_etag)).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(refreshed_headers["etag"].to_str().unwrap(), list_etag);
    sqlx::query(
        "INSERT INTO session_transcripts (id, turn_id, channel_id, agent_id, created_at)
         VALUES (90, 'expired-turn', '99', 'page-agent', NOW() - interval '91 days'),
                (91, 'blank-channel', ' ', 'page-agent', NOW()),
                (92, 'foreign-channel', '98', 'foreign-agent', NOW())",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, filtered) = local_get(
        &app,
        &format!("{uri}?limit=50&channel_id=42&events=summary"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    let expected_channel: Vec<_> = std::iter::once("newer-turn".to_owned())
        .chain(
            (1..=23)
                .rev()
                .filter(|n| ![20, 21, 22].contains(n))
                .map(|n| format!("turn-{n}")),
        )
        .collect();
    assert_eq!(turn_ids(&filtered), expected_channel);
    assert_eq!(filtered.get("next_before"), Some(&Value::Null));
    assert_eq!(filtered["channels"].as_array().unwrap().len(), 4);
    for (index, (id, name, parent)) in [
        ("42", Some("Configured channel"), None),
        ("9991000001016301", Some("page-fallback"), Some("42")),
        ("44", None, None),
        ("43", Some("A thread"), Some("42")),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = &filtered["channels"][index];
        assert_eq!(channel["channel_id"], id);
        assert_eq!(channel["name"], json!(name));
        assert_eq!(channel["parent_channel_id"], json!(parent));
        let last_at =
            chrono::DateTime::parse_from_rfc3339(channel["last_at"].as_str().unwrap()).unwrap();
        assert_eq!(last_at.offset().local_minus_utc(), 0);
        let expected_last: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT MAX(created_at) FROM session_transcripts
             WHERE channel_id=$1 AND turn_id NOT LIKE 'foreign-%'",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(last_at.with_timezone(&chrono::Utc), expected_last);
    }
    let (status, summary) = local_get(&app, &summary_uri).await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    for (id, counts) in [
        ("turn-23", [1, 2, 1]),
        ("turn-22", [0, 1, 0]),
        ("turn-21", [0, 0, 0]),
    ] {
        let summary_row = summary["transcripts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["turn_id"] == id)
            .unwrap();
        assert_eq!(summary_row["events"], json!([]));
        let (status, detail) = local_get(&app, &format!("{uri}/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        let mut comparable = detail.clone();
        let events = detail["events"].as_array().unwrap();
        let actual_counts = [
            events.iter().filter(|e| e["kind"] == "tool_use").count(),
            events
                .iter()
                .filter(|e| e["kind"] == "error" || e["is_error"] == true)
                .count(),
            events.iter().filter(|e| e["kind"] == "thinking").count(),
        ];
        assert_eq!(actual_counts, counts);
        comparable["events"] = json!([]);
        comparable["event_summary"] =
            json!({"tools":counts[0], "errors":counts[1], "thinking":counts[2]});
        assert_eq!(summary_row, &comparable);
        if id == "turn-23" {
            assert_eq!(detail, legacy["transcripts"][0]);
        } else {
            assert!(detail.get("model").is_none());
            assert!(detail.get("cost_usd").is_none());
        }
    }
    for secret in [
        "tool-input-fixture",
        "tool-output-fixture",
        "reasoning-fixture",
    ] {
        assert!(!summary.to_string().contains(secret));
    }
    let (status, next_summary) =
        local_get(&app, &format!("{summary_uri}&before={first_cursor}")).await;
    assert_eq!(status, StatusCode::OK, "{next_summary}");
    assert!(next_summary.get("channels").is_none());
    for suffix in [
        "?before=",
        "?before=%21",
        "?before=AA",
        &format!("?before={first_cursor}%3D"),
        "?events=bad",
    ] {
        let (status, error) = local_get(&app, &format!("{uri}{suffix}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{suffix}: {error}");
        assert_eq!(error["code"], "validation");
        assert_eq!(
            error["context"]["reason"],
            if suffix.starts_with("?events") {
                "invalid_events"
            } else {
                "invalid_cursor"
            }
        );
    }
    for id in [
        "foreign-direct",
        "foreign-session-turn",
        "foreign-dispatch-turn",
        "missing-turn",
    ] {
        let (status, error) = local_get(&app, &format!("{uri}/{id}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}: {error}");
        assert_eq!(error["code"], "not_found");
        assert_eq!(error["context"]["reason"], "transcript_not_found");
    }
    let (status, error) = local_get(&app, "/api/agents/%20page-agent%20/transcripts/turn-23").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["context"]["reason"], "transcript_not_found");
    for uri in [
        "/api/agents/missing-agent/transcripts",
        "/api/agents/missing-agent/transcripts/turn-23",
    ] {
        let (status, error) = local_get(&app, uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {error}");
        assert_eq!(error["code"], "not_found");
        assert_eq!(error["context"]["reason"], "agent_not_found");
    }

    sqlx::raw_sql(
        "INSERT INTO session_transcripts (id, turn_id, channel_id, agent_id, created_at)
         SELECT n, 'extra-' || n, n::text, 'page-agent', NOW() - interval '2 days'
         FROM generate_series(100, 151) AS seq(n)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, page) = local_get(&app, &summary_uri).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let actual_channels = page["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["channel_id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let expected_channels = ["42", "9991000001016301", "44", "43"]
        .into_iter()
        .map(str::to_owned)
        .chain((106..=151).rev().map(|n| n.to_string()))
        .collect::<Vec<_>>();
    assert_eq!(actual_channels, expected_channels);
    pool.close().await;
    db.drop().await;
}

pub(in crate::server::routes) async fn assert_intake_routing_audit(
    pool: &sqlx::PgPool,
    app: &Router,
) {
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode, RanLocalReason, pg_tests::ctx_for_channel,
        try_route_intake,
    };

    sqlx::raw_sql(
        r#"
        INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail) VALUES
            ('task_dispatch', 'old-route', 'capability_route_selected', 'api:other',
             '{"agent_id":"audit-agent","eligible_candidates":5}'),
            ('task_dispatch', 'old-route', 'capability_route_selected', 'system:dispatch-routing-v1',
             '{"agent_id":"old-agent","eligible_candidates":7}');
        UPDATE agents SET discord_channel_id='audit-label', preferred_intake_node_labels='["unreal"]'
            WHERE id='audit-agent';
        INSERT INTO worker_nodes (instance_id, labels, capabilities, last_heartbeat_at)
            SELECT node, '["unreal"]'::jsonb, '{"intake_worker":{"enabled":true,"providers":["claude"]}}'::jsonb,
                NOW() FROM unnest(ARRAY['audit-runner-a', 'audit-runner-b']) AS nodes(node);
        INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat)
            VALUES ('audit-owner-session', 'claude', 'audit-owned', 'audit-runner-b', 'turn_active', NOW());
        "#,
    )
    .execute(pool)
    .await
    .unwrap();

    let route = async |mode, channel| {
        let mut ctx = ctx_for_channel(mode, channel);
        ctx.policy_channel_id = "audit-label";
        try_route_intake(pool, &ctx).await
    };
    assert!(matches!(
        route(IntakeRoutingMode::Observe, "audit-observe").await,
        IntakeRouterDecision::Observed { .. }
    ));
    assert!(matches!(
        route(IntakeRoutingMode::Disabled, "audit-disabled").await,
        IntakeRouterDecision::RanLocal { .. }
    ));
    let mut expected = Vec::new();
    for (channel, target, rule, candidates) in [
        (
            "audit-label",
            "audit-runner-a",
            "preferred_label_match",
            json!(2),
        ),
        (
            "audit-owned",
            "audit-runner-b",
            "live_session_owner",
            json!(null),
        ),
    ] {
        let decision = route(IntakeRoutingMode::Enforce, channel).await;
        let IntakeRouterDecision::Forwarded {
            target_instance_id,
            outbox_id,
            ..
        } = decision
        else {
            panic!("unexpected routing result: {decision:?}")
        };
        assert_eq!(target_instance_id, target);
        expected.push((format!("intake:{outbox_id}"), target, rule, candidates));
    }

    let unbound = ctx_for_channel(IntakeRoutingMode::Enforce, "audit-unbound");
    assert!(matches!(
        try_route_intake(pool, &unbound).await,
        IntakeRouterDecision::RanLocal {
            reason: RanLocalReason::NoAgentForChannel
        }
    ));
    sqlx::query("ALTER TABLE audit_logs ADD CHECK (entity_id <> 'intake:audit-error:9999')")
        .execute(pool)
        .await
        .unwrap();
    for channel in ["audit-local", "audit-error"] {
        let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, channel);
        ctx.policy_channel_id = "audit-label";
        ctx.node_override_instance_id = Some(ctx.leader_instance_id);
        assert!(matches!(
            try_route_intake(pool, &ctx).await,
            IntakeRouterDecision::RanLocal {
                reason: RanLocalReason::NodeOverrideIsLeader
            }
        ));
    }
    expected.push((
        "intake:audit-local:9999".into(),
        "leader-1",
        "explicit_node_override",
        json!(null),
    ));
    let peer = Some("203.0.113.7:1");
    let read = async |path: &str| {
        let (status, body) = get_from(
            app,
            path,
            peer,
            &[("authorization", "Bearer fixture-token")],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        body
    };
    let all = read("/api/audit-logs").await;
    assert!(
        all["logs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["actor"] != "system:dispatch-routing-v1")
    );
    let path = "/api/audit-logs?entity=task_dispatch";
    assert_eq!(
        get_from(app, path, peer, &[]).await.0,
        StatusCode::UNAUTHORIZED
    );
    let audit = read(path).await;
    let logs = audit["logs"].as_array().unwrap();
    assert_eq!(logs.len(), expected.len() + 2);
    for row in logs {
        assert!(row.get("detail").is_none());
        if row["entity_id"] == "old-route" {
            assert!(row.get("decision_trace").is_none());
        }
    }
    let local =
        read("/api/audit-logs?entity=task_dispatch&entityId=intake%3Aaudit-local%3A9999").await;
    assert_eq!(local["logs"].as_array().unwrap().len(), 1);
    let routing =
        crate::services::cluster::intake_routing_config::effective_intake_routing_config();
    assert_eq!(
        read("/api/agents/audit-agent/execution-node").await,
        json!({"default_node_id": null, "routing_enforced": routing.mode_is_enforce()})
    );
    let timeline = read("/api/agents/audit-agent/timeline").await;
    let events = timeline["events"].as_array().unwrap();
    assert_eq!(events.len(), expected.len());
    for (id, target, rule, candidates) in expected {
        let log = logs.iter().find(|row| row["entity_id"] == id).unwrap();
        let trace = &log["decision_trace"];
        assert_eq!(trace["policy_name"], "intake_routing");
        assert_eq!(trace["hit_policy"], "first_match");
        assert_eq!(trace["matched_rule_ids"], json!([rule]));
        assert_eq!(trace["inputs"]["target_instance_id"], target);
        assert_eq!(trace["inputs"]["eligible_candidates"], candidates);
        assert_eq!(trace["inputs"]["requirements_checked"], false);
        if rule == "preferred_label_match" {
            assert_eq!(trace["inputs"]["preferred_labels"], json!(["unreal"]));
        }
        let event = events
            .iter()
            .find(|row| row["detail"]["dispatch_id"] == id)
            .unwrap();
        assert_eq!(event["source"], "dispatch");
        assert_eq!(event["type"], "routing");
        assert_eq!(event["title"], target);
        assert_eq!(event["status"], "selected");
        assert_eq!(&event["decision_trace"], trace);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn delegation_at_queue_front_waits_only_for_another_active_turn() {
    use crate::domain::provider::ProviderKind::Codex;
    use crate::services::agents::delegation::RequestStage;
    use crate::services::chat::handoff::delegation_stage;
    use crate::services::provider::CancelToken;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    let channel = 7_340_924;
    let (_, handle) = hold_inputs(Codex, channel, &[]).await;
    let token = std::sync::Arc::new(CancelToken::new());
    assert!(
        handle
            .try_start_turn(token, 1_u64.into(), 65_u64.into())
            .await
    );
    let context = json!({"origin":"headless","metadata":{"human_input":{"origin_id":"next"}}});
    handle
        .v2_admit_ticket_with_context(queued_input(channel, 66), "t-66".into(), context)
        .await
        .unwrap();
    assert_eq!(
        delegation_stage(channel, "next".into()).await,
        RequestStage::Queued
    );
    handle
        .finish_turn(QueuePersistenceContext::new(&Codex, "", None))
        .await;
    assert_eq!(
        delegation_stage(channel, "next".into()).await,
        RequestStage::Posted
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn thread_worker_live_origin_lookup_and_stop_pg() {
    use crate::domain::provider::ProviderKind::{Claude, Codex};
    use crate::services::agents::delegation::{
        DelegationOrigin, DelegationTerms, RequestStage, RequesterWake, RequesterWaker,
        WakeOutcome, handoff_origin, keep_accept_card, observe_request_stage, record_target,
        request_stage_label, require_superseded_stopped, wake_overdue_delegations,
    };
    use crate::services::chat::handoff::delegation_stage;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (bound, thread) = (7_340_921_u64, 7_340_922_u64);
    let seed = crate::db::agents::insert_agent_channels_for_tests;
    seed(&pool, "requester", Some("7340920"), None).await;
    let retried = 7_340_923_u64;
    let (cc, cdx) = (bound.to_string(), retried.to_string());
    seed(&pool, "threaded", Some(&cc), Some(&cdx)).await;
    let mut terms = DelegationTerms::from_request(true, "requester", None, None, None).unwrap();
    terms.requester_channel = 7_340_920;
    terms.requester_provider = "claude".into();
    terms.next_check_at_ms = Some(chrono::Utc::now().timestamp_millis() - 1);
    let handoff = handoff_origin(&pool, "requester", "threaded", true, None, None, None);
    let handoff = handoff.await.unwrap();
    let specialist = handoff.delegation.unwrap().origin.id();
    record_target(&pool, handoff.metadata.as_ref(), bound, &terms, None)
        .await
        .unwrap();
    let (_, codex) = hold_inputs(Codex, retried, &[(65, ""), (66, specialist.as_str())]).await;
    observe_request_stage(
        &pool,
        std::slice::from_ref(&specialist),
        retried,
        delegation_stage(retried, specialist.clone()).await,
    )
    .await;
    wake_overdue_delegations(&pool, None).await.unwrap();
    let posts: Vec<String> =
        sqlx::query_scalar("SELECT content FROM message_outbox WHERE target='channel:7340920'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].contains("(1/3) · 진행 없음"));
    send_held(&codex, "codex", Vec::new()).await;
    let handoff = handoff_origin(&pool, "requester", "threaded", true, None, None, None);
    let handoff = handoff.await.unwrap();
    let origin = handoff.delegation.unwrap().origin.id();
    terms.thread_parent = Some(bound);
    record_target(&pool, handoff.metadata.as_ref(), thread, &terms, None)
        .await
        .unwrap();
    keep_accept_card(
        &pool,
        &DelegationOrigin::parse(&origin).unwrap(),
        json!({"id":"121"}),
    )
    .await
    .unwrap();
    #[derive(Default)]
    struct Surface {
        edits: std::sync::Mutex<Vec<(u64, u64, Value)>>,
        replies: std::sync::Mutex<Vec<RequesterWake>>,
    }
    #[async_trait::async_trait]
    impl RequesterWaker for Surface {
        async fn edit(
            &self,
            origin: &DelegationOrigin,
            worker: u64,
            data: &Value,
        ) -> Result<(), String> {
            self.edits
                .lock()
                .unwrap()
                .push((origin.requester_channel, worker, data.clone()));
            Ok(())
        }
        async fn wake(
            &self,
            _: &sqlx::PgPool,
            reply: RequesterWake,
        ) -> Result<WakeOutcome, String> {
            self.replies.lock().unwrap().push(reply);
            Ok(WakeOutcome::Submitted)
        }
    }
    let surface = Surface::default();
    let app = router_with(crate::config::Config::default(), Some(pool.clone()));
    let uri = format!("/agents/threaded/input-result?origin_id={specialist}");
    let (status, body) = local_get(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel_id"], retried.to_string(), "{body}");
    assert_eq!(body["progress"]["stage"], "queued");
    let uri = format!("/agents/threaded/input-result?origin_id={origin}");
    let (status, body) = local_get(&app, &uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["progress"]["stage"], "posted");
    let gate = require_superseded_stopped(&pool, "requester", Some(&origin)).await;
    assert_eq!(gate, Err((409, "superseded_stop_unconfirmed")));

    let (_, claude) = hold_inputs(Claude, bound, &[(55, origin.as_str())]).await;
    send_held(&claude, "claude", Vec::new()).await;
    hold_recorded(thread, 77, &[origin.to_string()]);
    observe_request_stage(
        &pool,
        std::slice::from_ref(&origin),
        thread,
        delegation_stage(thread, origin.clone()).await,
    )
    .await;
    let execution = format!("discord:{thread}:77");
    let (status, body) = local_get(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["execution_id"], execution, "{body}");
    assert_eq!(body["channel_id"], thread.to_string(), "{body}");
    assert_eq!(body["progress"]["stage"], "posted");
    let gate = require_superseded_stopped(&pool, "requester", Some(&origin)).await;
    assert_eq!(gate, Err((409, "superseded_delegation_not_stopped")));
    let gate = require_superseded_stopped(&pool, "threaded", Some(&origin)).await;
    assert_eq!(gate, Err((403, "superseded_requester_mismatch")));
    wake_overdue_delegations(&pool, Some(&surface))
        .await
        .unwrap();
    {
        let edits = surface.edits.lock().unwrap();
        assert_eq!(edits.len(), 1);
        let (asked, worker, card) = &edits[0];
        assert_eq!((*asked, *worker), (7_340_920, thread));
        assert_eq!(card["card"]["id"], "121");
        assert_eq!(card["overdue"], true);
        assert_eq!(card["overdue_count"], 0);
        assert!(card["overdue_reason"].is_null());
        assert_eq!(card["hold"], true);
        assert_eq!(
            Some(request_stage_label(card)),
            body["progress"]["label"].as_str()
        );
        assert!(surface.replies.lock().unwrap().is_empty());
    }
    let inputs = std::slice::from_ref(&origin);
    observe_request_stage(&pool, inputs, bound, RequestStage::Read).await;
    assert_eq!(local_get(&app, &uri).await.1["progress"]["stage"], "posted");
    for (index, proof, expected) in [
        (2, RequestStage::Received, "received"),
        (3, RequestStage::Read, "read"),
    ] {
        observe_request_stage(&pool, inputs, thread, proof).await;
        observe_request_stage(&pool, inputs, thread, RequestStage::Queued).await;
        let (status, body) = local_get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["progress"]["stage"], expected);
        wake_overdue_delegations(&pool, Some(&surface))
            .await
            .unwrap();
        let edits = surface.edits.lock().unwrap();
        assert_eq!(edits.len(), index);
        assert_eq!(
            Some(request_stage_label(&edits[index - 1].2)),
            body["progress"]["label"].as_str()
        );
    }
    assert!(surface.replies.lock().unwrap().is_empty());

    let stop = |channel: u64, fence: Value| {
        let app = app.clone();
        async move {
            let request = Request::builder()
                .method("POST")
                .uri(format!("/turns/{channel}/cancel"))
                .body(Body::from(fence.to_string()))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
            (
                status,
                body["error"].as_str().unwrap_or_default().to_string(),
            )
        }
    };
    let fence = |requester: &str, execution: &str| {
        json!({"requester_agent_id": requester, "delegation_origin_id": origin,
            "expected_execution_id": execution})
    };
    let other = format!("discord:{thread}:78");
    for (channel, body, expected) in [
        (
            thread,
            json!({"delegation_origin_id": origin}),
            (400, "delegation_stop_fence_incomplete"),
        ),
        (
            thread,
            fence("threaded", &execution),
            (403, "delegation_requester_mismatch"),
        ),
        (
            thread,
            fence("requester", &other),
            (409, "delegation_execution_changed"),
        ),
        (
            bound,
            fence("requester", &format!("discord:{bound}:55")),
            (409, "delegation_execution_changed"),
        ),
    ] {
        let (status, error) = stop(channel, body.clone()).await;
        assert_eq!((status, error.as_str()), expected, "{body}");
    }

    let cancelled = crate::db::turns::TerminalOutcome::Cancelled;
    let parent = thread.to_string();
    commit_receipt(
        &pool,
        &execution,
        &parent,
        "antigravity",
        &origin,
        cancelled,
        None,
    )
    .await;
    let gate = require_superseded_stopped(&pool, "requester", Some(&origin)).await;
    assert_eq!(gate, Ok(()));
    let (status, error) = stop(thread, fence("requester", &execution)).await;
    assert_eq!((status, error.as_str()), (409, "delegation_already_ended"));
    wake_overdue_delegations(&pool, Some(&surface))
        .await
        .unwrap();
    {
        let edits = surface.edits.lock().unwrap();
        assert_eq!(edits.len(), 4);
        assert_eq!(edits[3].2["phase"], "cancelled");
        assert_eq!(edits[3].2["card"]["id"], "121");
        assert_eq!(request_stage_label(&edits[3].2), "진행 중");
    }
    {
        let replies = surface.replies.lock().unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            (replies[0].requester_agent.as_str(), replies[0].channel),
            ("requester", 7_340_920)
        );
        assert!(replies[0].prompt.contains("cancelled"));
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn imessage_single_turn_answer_and_tool_completion_pg() {
    use crate::db::imsg_reply::{channel, read_obligation};
    use crate::services::agents::input_result::imessage_answer;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (i, (provider, span, allowed)) in [
        ("claude", Some("self"), true),
        ("codex", Some("self"), true),
        ("antigravity", Some("self"), true),
        ("claude", None, false),
        ("claude", Some("foreign"), false),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("fixture-{i}");
        let turn = format!("discord:27:{}", i + 1);
        channel::confirm(
            &pool,
            &json!({"channel":true,"person":7,"origin":id,"agent":"fixture",
            "channel_id":"27","hash":"test","turn":turn,"target":{"provider":provider}}),
        )
        .await
        .unwrap();
        commit_receipt(
            &pool,
            &turn,
            "27",
            provider,
            &id,
            crate::db::turns::TerminalOutcome::Completed,
            None,
        )
        .await;
        sqlx::query(
            "UPDATE turns SET consumed_origin_ids = consumed_origin_ids || $2 WHERE turn_id = $1",
        )
        .bind(&turn)
        .bind(crate::db::turns::human_origin(&turn))
        .execute(&pool)
        .await
        .unwrap();
        let row = read_obligation(&pool, &id).await.unwrap().unwrap();
        assert_eq!(imessage_answer(&pool, &row).await, None);
        let events = json!([{"kind":"tool_use","span_id":"self"},
            {"kind":"task","span_id":span,"status":"completed"},
            {"kind":"assistant","content":"answer <@123>"},
            {"kind":"result","status":"success","content":"answer <@123>"}]);
        sqlx::query(
            "INSERT INTO session_transcripts(turn_id,channel_id,provider,events_json)
            VALUES ($1,'27',$2,$3)",
        )
        .bind(&turn)
        .bind(provider)
        .bind(events)
        .execute(&pool)
        .await
        .unwrap();
        let expected = if allowed {
            "answer"
        } else {
            "디스코드에서 확인해 주세요."
        };
        assert_eq!(
            imessage_answer(&pool, &row).await.as_deref(),
            Some(expected),
            "{provider}"
        );
    }
    pool.close().await;
    db.drop().await;
}

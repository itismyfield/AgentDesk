use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::Value;

use super::discord_units_tests::send_resolved_manual_message;
use super::{DiscordOutboundClient, ManualOutboundDeliveryId};
use crate::domain::outbound::port::DispatchMessagePostErrorKind;
use crate::services::chat::outbound::send_gate::production_manual_outbound_client;
use crate::services::chat::outbound::send_gate::wire_support::{CHANNEL_ID, discord_message_json};
use crate::services::chat::outbound::{OutboundDeduper, outbound_fingerprint};
use crate::services::chat::test_fixtures::discord_http::MockDiscord;
use crate::test_support::wait::{WAIT_CAP, await_within};

#[derive(Clone, Default)]
struct WireState {
    payloads: Arc<Mutex<Vec<Value>>>,
}

async fn discord_rest(State(state): State<WireState>, request: Request<Body>) -> Response {
    if request.method() != Method::POST
        || request.uri().path() != format!("/api/v10/channels/{CHANNEL_ID}/messages")
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .expect("read create-message body");
    let payload: Value = serde_json::from_slice(&body).expect("serialized Discord JSON");
    let content = payload["content"].as_str().unwrap_or_default().to_string();
    let id = {
        let mut payloads = state.payloads.lock().expect("payload lock");
        payloads.push(payload);
        9000 + payloads.len() as u64
    };
    Json(discord_message_json(id, &content)).into_response()
}

#[tokio::test]
async fn manual_delivery_posts_preserve_discord_length_rejection() {
    let detail = "Invalid Form Body (content: too long)";
    let api = await_within(
        MockDiscord::start_with(Arc::new(move |_, _| {
            Some((400, serde_json::json!({"code":50035,"message":"Invalid Form Body","errors":{"content":{"_errors":[{"code":"BASE_TYPE_MAX_LENGTH","message":"too long"}]}}})))
        })),
        WAIT_CAP,
    )
    .await;
    let client = production_manual_outbound_client(api.http.clone());
    let channel = CHANNEL_ID.to_string();
    let content = "manual notification";
    let post = await_within(client.post_message(&channel, content), WAIT_CAP).await;
    let nonce_post = await_within(
        client.post_message_with_nonce(&channel, content, "manual-length-test"),
        WAIT_CAP,
    )
    .await;
    for (operation, result) in [("plain post", post), ("nonce post", nonce_post)] {
        let error = result.expect_err("Discord rejected the manual delivery request");
        assert_eq!(
            error.kind(),
            DispatchMessagePostErrorKind::MessageTooLong,
            "{operation}"
        );
        assert_eq!(error.to_string(), detail, "{operation}");
    }
}

#[tokio::test]
async fn manual_delivery_reports_missing_access_as_a_permanent_refusal() {
    let api = await_within(
        MockDiscord::start_with(Arc::new(|_, _| {
            Some((
                403,
                serde_json::json!({"code": 50001, "message": r#"Missing Access for "announce""#}),
            ))
        })),
        WAIT_CAP,
    )
    .await;
    let client = production_manual_outbound_client(api.http.clone());
    let channel = CHANNEL_ID.to_string();
    let request = super::ResolvedManualMessage {
        channel_id_raw: CHANNEL_ID,
        target: &format!("channel:{CHANNEL_ID}"),
        pg_pool: None,
        record_transcript: false,
        transcript_source_label: None,
        notification: super::ManualNotification {
            channel_id: &channel,
            content: "routine attention",
            source: "routine-runtime",
            bot: "antigravity",
            summary: None,
            delivery_id: None,
            routine_nonce_enabled: false,
        },
    };
    let (status, body) = await_within(
        send_resolved_manual_message(&client, &OutboundDeduper::new(), request),
        WAIT_CAP,
    )
    .await;
    assert_eq!(status, "403 Forbidden", "{body}");
    let error: Value = serde_json::from_str(&body).unwrap();
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains(r#"Missing Access for "announce""#),
        "{body}"
    );
}

#[tokio::test]
async fn oversize_manual_delivery_distinguishes_discord_refusal_from_retry() {
    let content = "x".repeat(2001);
    let channel = CHANNEL_ID.to_string();
    let target = format!("channel:{CHANNEL_ID}");
    for (code, status) in [
        (400, "422 Unprocessable Entity"),
        (403, "403 Forbidden"),
        (404, "404 Not Found"),
        (409, "409 Conflict"),
        (429, "429 Too Many Requests"),
        (503, "500 Internal Server Error"),
    ] {
        let api = await_within(
            MockDiscord::start_with(Arc::new(move |_, _| {
                Some((
                    code,
                    serde_json::json!({"code":50001,"message":"test send rejection"}),
                ))
            })),
            WAIT_CAP,
        )
        .await;
        let client = production_manual_outbound_client(api.http.clone());
        for bot in ["announce", "notify"] {
            let (actual, body) = await_within(
                send_resolved_manual_message(
                    &client,
                    &OutboundDeduper::new(),
                    super::ResolvedManualMessage {
                        channel_id_raw: CHANNEL_ID,
                        target: &target,
                        pg_pool: None,
                        record_transcript: false,
                        transcript_source_label: None,
                        notification: super::ManualNotification {
                            channel_id: &channel,
                            content: &content,
                            source: "routine-runtime",
                            bot,
                            summary: None,
                            delivery_id: None,
                            routine_nonce_enabled: false,
                        },
                    },
                ),
                WAIT_CAP,
            )
            .await;
            assert_eq!(actual, status, "{bot}: {body}");
            assert!(body.contains("test send rejection"), "{body}");
        }
        let requests = api.requests_for(CHANNEL_ID);
        assert_eq!(requests.len(), 2);
        assert!(requests[0].contains("name=\"payload_json\""));
        assert!(!requests[1].contains("name=\"payload_json\""));
        assert!(api.successful_requests_for(CHANNEL_ID).is_empty());
    }
}

#[tokio::test]
async fn production_serenity_inline_path_serializes_canonical_durable_row_nonces() {
    let state = WireState::default();
    let payloads = state.payloads.clone();
    let app = Router::new().fallback(any(discord_rest)).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind Discord proxy");
    let proxy = format!("http://{}", listener.local_addr().expect("proxy address"));
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve Discord proxy");
    });
    let http = Arc::new(
        serenity::all::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    );
    let client = production_manual_outbound_client(http);

    async fn send(
        client: &super::SerenityManualOutboundClient,
        source: &str,
        row_id_spelling: &str,
        correlation_variant: &str,
        content: &str,
        enabled: bool,
    ) {
        let correlation_id = format!(
            "message_outbox:{source}:routine_input:{correlation_variant}session-{row_id_spelling}"
        );
        let semantic_event_id = format!("message_outbox:{row_id_spelling}:deliver");
        let dedup = OutboundDeduper::new();
        let request = super::ResolvedManualMessage {
            channel_id_raw: CHANNEL_ID,
            target: &format!("channel:{CHANNEL_ID}"),
            pg_pool: None,
            record_transcript: false,
            transcript_source_label: None,
            notification: super::ManualNotification {
                channel_id: &(CHANNEL_ID).to_string(),
                content,
                source,
                bot: "notify",
                summary: None,
                delivery_id: Some(ManualOutboundDeliveryId {
                    correlation_id: &correlation_id,
                    semantic_event_id: &semantic_event_id,
                }),
                routine_nonce_enabled: enabled,
            },
        };
        let result = send_resolved_manual_message(client, &dedup, request).await;
        assert_eq!(result.0, "200 OK");
    }

    send(
        &client,
        "routine-runtime",
        "41",
        "terminal-a:",
        "first content",
        true,
    )
    .await;
    send(
        &client,
        "routine-runtime",
        "041",
        "retry-b:",
        "changed retry content",
        true,
    )
    .await;
    send(
        &client,
        "routine-runtime",
        "42",
        "terminal-a:",
        "distinct row",
        true,
    )
    .await;
    send(
        &client,
        "routine-runtime",
        "43",
        "terminal-a:",
        "untrusted delivery",
        false,
    )
    .await;
    send(
        &client,
        "lifecycle_notifier",
        "44",
        "terminal-a:",
        "wrong source",
        true,
    )
    .await;
    server.abort();

    let payloads = payloads.lock().expect("payload lock");
    assert_eq!(payloads.len(), 5);
    let expected_41 = outbound_fingerprint(&["routine-input-message-outbox-delivery", "41"]);
    let expected_42 = outbound_fingerprint(&["routine-input-message-outbox-delivery", "42"]);
    assert_eq!(payloads[0]["nonce"], expected_41);
    assert_eq!(payloads[0]["enforce_nonce"], true);
    assert_eq!(payloads[1]["nonce"], expected_41);
    assert_eq!(payloads[1]["enforce_nonce"], true);
    assert_eq!(payloads[2]["nonce"], expected_42);
    assert_eq!(payloads[2]["enforce_nonce"], true);
    assert_eq!(payloads[0]["nonce"], payloads[1]["nonce"]);
    assert_ne!(payloads[0]["nonce"], payloads[2]["nonce"]);
    for payload in &payloads[3..5] {
        assert!(payload.get("nonce").is_none());
        assert_eq!(payload.get("enforce_nonce"), Some(&Value::Bool(false)));
    }
}

#[tokio::test]
async fn oversize_routine_incident_attachment_and_chunked_delivery_carry_durable_row_nonces() {
    use super::{ManualNotification, ResolvedManualMessage, send_authorized_manual_message};
    use crate::services::chat::outbound::send_gate::{ManualOutboundOptions, wire_support};

    let (wire, client, server) = wire_support::client().await;
    let content = "장문 알림 🧪".repeat(550);
    let chunk_count = crate::domain::message_split::split_message(&content).len();
    assert!(chunk_count > 1);
    let channel = CHANNEL_ID.to_string();
    let target = format!("channel:{channel}");
    let delivery_id = ManualOutboundDeliveryId {
        correlation_id: "message_outbox:routine-runtime:routine_failure_incident:routine:r1:failure_incident:run-1",
        semantic_event_id: "message_outbox:41:deliver",
    };

    for trusted_internal_outbox in [true, true, false] {
        let options = ManualOutboundOptions {
            trusted_internal_outbox,
            ..Default::default()
        };
        for (bot, delivery) in [("announce", "summary+txt"), ("notify", "chunked")] {
            let dedup = OutboundDeduper::new();
            let (status, body) = await_within(
                send_authorized_manual_message(
                    &client,
                    &dedup,
                    ResolvedManualMessage {
                        channel_id_raw: CHANNEL_ID,
                        target: &target,
                        pg_pool: None,
                        record_transcript: false,
                        transcript_source_label: None,
                        notification: ManualNotification {
                            channel_id: &channel,
                            content: &content,
                            bot,
                            source: "routine-runtime",
                            summary: None,
                            delivery_id: Some(delivery_id),
                            routine_nonce_enabled: false,
                        },
                    },
                    &options,
                ),
                WAIT_CAP,
            )
            .await
            .reply();
            assert_eq!(status, "200 OK", "{body}");
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["delivery"], delivery);
        }
    }
    server.abort();

    let payloads = wire.payloads.lock().unwrap();
    let base = outbound_fingerprint(&["routine-incident-message-outbox-delivery", "41"]);
    let mut nonces = std::collections::HashSet::from([base.clone()]);
    let stride = 1 + chunk_count;
    assert_eq!(payloads.len(), 3 * stride);
    for attempt in 0..3 {
        let offset = attempt * stride;
        let (attachment, raw) = &payloads[offset];
        assert!(String::from_utf8_lossy(raw).contains("name=\"payload_json\""));
        if attempt < 2 {
            assert_eq!(attachment["nonce"], base);
            assert_eq!(attachment["enforce_nonce"], true);
        }
        for index in 0..chunk_count {
            let (chunk, raw) = &payloads[offset + 1 + index];
            assert_eq!(raw.first(), Some(&b'{'));
            if attempt < 2 {
                let nonce = outbound_fingerprint(&[&base, &index.to_string()]);
                assert!(nonce.len() <= 16);
                assert_eq!(chunk["nonce"], nonce);
                assert_eq!(chunk["enforce_nonce"], true);
                if attempt == 0 {
                    assert!(nonces.insert(nonce));
                }
            }
        }
    }
    for (payload, _) in &payloads[2 * stride..] {
        assert!(payload.get("nonce").is_none());
        assert_eq!(payload["enforce_nonce"], false);
    }
}

use super::{ManualNotification, ResolvedManualMessage};
use crate::services::chat::outbound::send_gate::wire_support::{WirePayload, client};
const MENTION_CONTENT: &str = "<@1234> @everyone @here <@&5678> 한국어";

fn assert_user_only_mentions(payload: &Value) {
    assert_eq!(
        payload["allowed_mentions"]["parse"],
        serde_json::json!(["users"])
    );
    assert!(payload["content"].as_str().unwrap().contains("<@1234>"));
}

async fn text_mentions_on_wire(
    content: &str,
    bot: &str,
    summary: Option<&str>,
    nonce: bool,
) -> Vec<WirePayload> {
    let (state, client, task) = client().await;
    let (status, body) = send_resolved_manual_message(
        &client,
        &OutboundDeduper::new(),
        ResolvedManualMessage {
            channel_id_raw: 7001,
            target: "channel:7001",
            pg_pool: None,
            record_transcript: false,
            transcript_source_label: None,
            notification: ManualNotification {
                channel_id: "7001",
                content,
                bot,
                source: "routine-runtime",
                summary,
                delivery_id: nonce.then_some(ManualOutboundDeliveryId {
                    correlation_id: "message_outbox:routine-runtime:routine_input:test:channel:7001",
                    semantic_event_id: "message_outbox:41:deliver",
                }),
                routine_nonce_enabled: nonce,
            },
        },
    )
    .await;
    assert_eq!(status, "200 OK", "wire delivery failed: {body}");
    let payloads = state.payloads.lock().unwrap().clone();
    task.abort();
    payloads
}

#[tokio::test]
async fn chunked_wire_allowed_mentions_preserve_users_in_every_request() {
    let content = format!("{MENTION_CONTENT}\n").repeat(100);
    let payloads = text_mentions_on_wire(&content, "notify", None, false).await;
    let expected = crate::domain::message_split::split_message(&content);
    assert!(payloads.len() > 1);
    assert_eq!(payloads.len(), expected.len());
    for ((payload, _), chunk) in payloads.iter().zip(expected) {
        assert_eq!(payload["content"], chunk);
        assert_user_only_mentions(payload);
    }
}

#[tokio::test]
async fn lost_text_receipt_retries_with_same_nonce_and_reservation() {
    let (state, client, task) = client().await;
    state
        .lose_next_receipt
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let dedup = OutboundDeduper::new();
    let send = |content| {
        send_resolved_manual_message(
            &client,
            &dedup,
            ResolvedManualMessage {
                channel_id_raw: CHANNEL_ID,
                target: "channel:7001",
                pg_pool: None,
                record_transcript: false,
                transcript_source_label: None,
                notification: ManualNotification {
                    channel_id: "7001",
                    content,
                    bot: "notify",
                    source: "routine-runtime",
                    summary: None,
                    delivery_id: Some(ManualOutboundDeliveryId {
                        correlation_id: "message_outbox:routine-runtime:routine_input:retry:channel:7001",
                        semantic_event_id: "message_outbox:99:deliver",
                    }),
                    routine_nonce_enabled: true,
                },
            },
        )
    };
    assert_eq!(send("fixed text").await.0, "500 Internal Server Error");
    assert_eq!(send("changed text").await.0, "409 Conflict");
    assert_eq!(send("fixed text").await.0, "200 OK");
    let payloads = state.payloads.lock().unwrap();
    assert_eq!(payloads.len(), 2);
    assert_eq!(payloads[0].0["content"], "fixed text");
    assert_eq!(
        payloads[0].0["nonce"],
        outbound_fingerprint(&["routine-input-message-outbox-delivery", "99"])
    );
    assert_eq!(payloads[0].0["nonce"], payloads[1].0["nonce"]);
    assert_eq!(payloads[0].0["enforce_nonce"], true);
    assert_eq!(payloads[1].0["enforce_nonce"], true);
    assert_eq!(state.messages.lock().unwrap().len(), 1);
    task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_restores_reply_contract_only_for_the_receiving_session_pg() {
    use crate::domain::agent_handoff::HandoffMessageKind;
    use crate::services::chat::{
        handoff::{ReplyRoute, build_agent_handoff_content, public_handoff},
        http::{Handoff, original_handoff},
        test_fixtures::recorder::Recorder,
    };
    use poise::serenity_prelude as discord;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let request = "원문\n줄바꿈과 ||기호||  그대로\n".repeat(32);
    let input = build_agent_handoff_content(
        "alice",
        "bob",
        &request,
        Some(HandoffMessageKind::Request),
        Some(true),
        ReplyRoute::Mailbox,
    );
    let first = std::sync::atomic::AtomicBool::new(true);
    let short_api = Recorder::start_with_status(Arc::new(move |_, _| {
        first
            .swap(false, std::sync::atomic::Ordering::Relaxed)
            .then(|| {
                (
                    StatusCode::BAD_REQUEST,
                    serde_json::json!({"code":50035,"message":"card rejected"}),
                )
            })
    }))
    .await;
    let mut short = production_manual_outbound_client(short_api.http.clone());
    let brief = build_agent_handoff_content(
        "alice",
        "bob",
        "확인",
        Some(HandoffMessageKind::Request),
        Some(true),
        ReplyRoute::Bound(crate::domain::agent_handoff::AgentHandoffChannelKind::Cdx),
    );
    short.handoff = Some(super::HandoffPost::new(
        &pool,
        None,
        &brief,
        public_handoff("alice", "bob", Some("#발신"), "확인"),
    ));
    short.post_message("7001", &brief).await.unwrap();
    let sent = short_api.take();
    let payload =
        |call: &str| serde_json::from_str::<Value>(call.splitn(3, ' ').nth(2).unwrap()).unwrap();
    let (card, plain) = (payload(&sent[0]), payload(&sent[1]));
    assert_eq!(card["components"][0]["type"], 17);
    assert_eq!(plain["content"], "**alice → bob** · #발신\n확인");
    assert_eq!(
        card["components"][0]["components"][0]["content"],
        plain["content"]
    );
    assert_eq!(card["nonce"], plain["nonce"]);
    assert!(
        sent.iter()
            .all(|call| !call.contains("회신 필수 계약") && !call.contains("send-to-agent"))
    );
    let api = Recorder::start().await;
    let mut client = production_manual_outbound_client(api.http.clone());
    client.handoff = Some(super::HandoffPost::new(
        &pool,
        None,
        &input,
        public_handoff("alice", "bob", None, &request),
    ));
    client.post_message("7001", &input).await.unwrap();
    drop(client);
    let calls = api.take();
    let posted = payload(&calls[0]);
    let mut event = discord_message_json(900001, "");
    event["components"] = posted["components"].clone();
    let mut incoming: discord::Message = serde_json::from_value(event).unwrap();
    let command = Some(incoming.author.id.get());
    assert!(matches!(
        original_handoff(Some(&pool), &incoming, Some(45))
            .await
            .unwrap(),
        Handoff::Ordinary
    ));
    for _ in 0..2 {
        let Handoff::Received(received) = original_handoff(Some(&pool), &incoming, command)
            .await
            .unwrap()
        else {
            panic!("missing input")
        };
        assert_eq!(received.content, input);
        assert!(received.content.contains("회신 필수 계약"));
        assert!(
            received
                .content
                .contains("send-to-agent --from <self> --to alice")
        );
        assert!(received.content.contains("--expect-reply false"));
    }
    incoming.id = discord::MessageId::new(900002);
    assert!(matches!(
        original_handoff(Some(&pool), &incoming, command)
            .await
            .unwrap(),
        Handoff::Duplicate
    ));
    let parts = &posted["components"][0]["components"];
    let full = format!("**alice → bob**\n{request}");
    let front = parts[0]["content"].as_str().unwrap();
    assert!(full.starts_with(front) && front.chars().count() == 200);
    assert_eq!(parts[1]["type"], 24);
    let item = &parts[1]["items"][0];
    assert_eq!(item["label"], "전문 보기");
    assert_eq!(item["expanded"], false);
    assert_eq!(item["components"][0]["content"], full);
    assert!(
        !calls[0].contains("회신 필수 계약"),
        "private contract on Discord"
    );
    assert!(!calls[0].contains("send-to-agent"));
}

//! Canonical outbound-v3 message helpers extracted from the gateway root.

use super::*;

#[cfg(test)]
mod placeholder_tests {
    use super::*;
    use axum::{
        Json, Router,
        body::Bytes,
        http::{Method, StatusCode, Uri},
        routing::any,
    };
    use std::sync::Mutex;
    use std::time::Duration;

    pub(super) async fn exercise(fail: bool) -> (Vec<String>, Vec<(String, String, String)>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let app = Router::new().route("/{*path}", any(move |method: Method, uri: Uri, body: Bytes| {
            let recorded = recorded.clone();
            async move {
                recorded.lock().unwrap_or_else(|e| e.into_inner())
                    .push((method.to_string(), uri.path().to_string(), String::from_utf8(body.to_vec()).unwrap()));
                if fail {
                    return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"code":50035,"message":"injected failure after effect"})));
                }
                (StatusCode::OK, Json(serde_json::json!({
                    "id":"99","channel_id":"7","content":"⠋ 계속 처리 중",
                    "author":{"id":"1","username":"bot","discriminator":"0001","avatar":null},
                    "timestamp":"2026-10-10T00:00:00+00:00","edited_timestamp":null,
                    "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],
                    "attachments":[],"embeds":[],"pinned":false,"type":0
                })))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .ratelimiter_disabled(true)
                .build(),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let shared = crate::services::discord::make_shared_data_for_tests();
        let post = send_intake_placeholder(
            http.clone(),
            shared.clone(),
            ChannelId::new(7),
            Some((ChannelId::new(7), MessageId::new(8))),
            false,
        )
        .await;
        let patch =
            edit_intake_placeholder(http, shared, ChannelId::new(7), MessageId::new(99)).await;
        server.abort();
        let result = vec![format!("{post:?}"), format!("{}", patch.is_ok())];
        let writes = calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(method, _, _)| method != "GET")
            .cloned()
            .collect();
        (result, writes)
    }

    pub(super) fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn real_post_patch_preserve_http_results_and_reply_reference() {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            dir.path().as_os_str(),
        );
        for fail in [false, true] {
            let (results, calls) = runtime().block_on(exercise(fail));
            let [
                (post_method, post_path, post),
                (patch_method, patch_path, patch),
            ] = calls.as_slice()
            else {
                panic!("expected one placeholder POST and one PATCH: {calls:?}");
            };
            assert_eq!(post_method, "POST");
            assert_eq!(post_path, "/api/v10/channels/7/messages");
            assert_eq!(patch_method, "PATCH");
            assert_eq!(patch_path, "/api/v10/channels/7/messages/99");
            assert_eq!(results[0].starts_with("Ok("), !fail, "{results:?}");
            assert_eq!(results[1], (!fail).to_string());
            let post: serde_json::Value = serde_json::from_str(post).unwrap();
            assert_eq!(post["content"], "⠋ 계속 처리 중");
            assert_eq!(post["message_reference"]["message_id"], "8");
            let patch: serde_json::Value = serde_json::from_str(patch).unwrap();
            assert_eq!(patch["content"], "⠋ 계속 처리 중");
            for payload in [post, patch] {
                assert_eq!(
                    payload["flags"],
                    serenity::MessageFlags::SUPPRESS_EMBEDS.bits()
                );
            }
        }
    }

    #[test]
    fn gateway_link_preview_policy_applies_to_post_edit_and_parent_thread_but_not_cards() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        use crate::services::discord::outbound::raw_output::tests as wire;
        use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

        isolated(|| {
            let fixture = Fixture::new();
            let parent = ChannelId::new(wire::CHANNEL);
            let thread = ChannelId::new(wire::CHANNEL + 1);
            let _parent = force_relation_for_test(parent.get(), Relation::NotChild);
            let _thread = force_relation_for_test(
                thread.get(),
                Relation::Child {
                    parent: parent.get(),
                },
            );
            let omitted = format!(
                "agents:\n  - id: relay\n    name: Relay\n    channels:\n      claude: {{id: '{}'}}\n",
                parent.get()
            );
            fixture.install(
                &omitted,
                &omitted.replace("name: Relay", "name: Relay\n    link_previews: true"),
            );

            for enabled in [false, true] {
                if enabled {
                    fixture.reload();
                }
                runtime().block_on(async {
                    let mock = wire::Mock::start((9001..=9008).map(wire::message).collect()).await;
                    let http = Arc::new(wire::client(&mock));
                    let shared =
                        crate::services::discord::make_shared_data_for_tests_with_storage(None);
                    let gateway = DiscordGateway::new(
                        http.clone(),
                        shared.clone(),
                        ProviderKind::Claude,
                        None,
                    );
                    let body = "answer https://example.com";
                    for channel in [parent, thread] {
                        let id = TurnGateway::send_message(&gateway, channel, body, true)
                            .await
                            .unwrap();
                        TurnGateway::edit_message(&gateway, channel, id, body, true)
                            .await
                            .unwrap();
                    }
                    let card = send_outbound_message_with_nonce_classified(
                        http.clone(),
                        shared.clone(),
                        thread,
                        body,
                        "adkpreviewcard",
                    )
                    .await
                    .unwrap();
                    edit_outbound_message_classified(http, shared, thread, card, body)
                        .await
                        .unwrap();
                    let control = TurnGateway::send_message(&gateway, thread, body, false)
                        .await
                        .unwrap();
                    TurnGateway::edit_message(&gateway, thread, control, body, false)
                        .await
                        .unwrap();
                    let requests = mock.requests();
                    assert_eq!(requests.len(), 8);
                    for (index, (_, payload)) in requests.iter().enumerate() {
                        let value: serde_json::Value = serde_json::from_slice(payload).unwrap();
                        let expected = if enabled && index < 4 {
                            0
                        } else {
                            serenity::MessageFlags::SUPPRESS_EMBEDS.bits()
                        };
                        assert_eq!(value["flags"], expected, "request {index}: {value}");
                    }
                });
            }
        });
    }

    #[test]
    fn queued_barrier_cancellation_prevents_http() {
        runtime().block_on(async {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let channel = ChannelId::new(7);
            let _flush = shared.answer_flush_barrier.begin_flush(channel);
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let recorded = calls.clone();
            let app = Router::new().route(
                "/{*path}",
                any(move || {
                    recorded.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async { StatusCode::BAD_REQUEST }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let http = Arc::new(
                serenity::HttpBuilder::new("test-token")
                    .proxy(format!("http://{}", listener.local_addr().unwrap()))
                    .ratelimiter_disabled(true)
                    .build(),
            );
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let mut send = Box::pin(send_intake_placeholder(http, shared, channel, None, true));
            assert!(
                tokio::time::timeout(Duration::from_millis(10), &mut send)
                    .await
                    .is_err()
            );
            drop(send);
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            server.abort();
        });
    }
}

#[cfg(test)]
#[path = "intake_placeholder_retirement_tests.rs"]
mod intake_placeholder_retirement_tests;

/// #3082 part B: only queued-turn notices wait behind an in-flight answer
/// flush. The bounded barrier is shared by the intake placeholder helper.
pub(super) async fn await_answer_flush_if_queued_notice(
    barrier: &Arc<super::super::answer_flush_barrier::AnswerFlushBarrier>,
    channel_id: ChannelId,
    is_queued_notice: bool,
) {
    if !is_queued_notice {
        return;
    }
    if !barrier
        .wait_for_flush(
            channel_id,
            super::super::answer_flush_barrier::ANSWER_FLUSH_WAIT_TIMEOUT,
            super::super::answer_flush_barrier::ANSWER_FLUSH_WAIT_HARD_CEILING,
        )
        .await
    {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!(
            "  [{ts}] ⏱ INTAKE: answer-flush barrier timed out for channel {}; posting queued card anyway (no deadlock)",
            channel_id
        );
    }
}

pub async fn edit_intake_placeholder(
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
) -> Result<(), ClassifiedOutboundEditError> {
    let placeholder = super::super::formatting::build_processing_status_block("⠋");
    edit_outbound_message_classified(http, shared, channel_id, message_id, &placeholder).await
}

pub async fn send_intake_placeholder(
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    reference: Option<(ChannelId, MessageId)>,
    // Only the queued-turn "📬" notice waits. Active placeholders pass false.
    is_queued_notice: bool,
) -> Result<MessageId, String> {
    await_answer_flush_if_queued_notice(&shared.answer_flush_barrier, channel_id, is_queued_notice)
        .await;

    let client = SerenityOutboundClient::new(http, shared, false);
    let placeholder = super::super::formatting::build_processing_status_block("⠋");
    let mut msg = gateway_outbound_message(channel_id, &placeholder);
    if let Some((reference_channel, reference_message)) = reference {
        msg = msg.with_reference(OutboundReferenceContext::reply_to(
            reference_channel,
            reference_message,
        ));
    }
    outbound_delivery_error(deliver_outbound(&client, shared_outbound_deduper(), msg).await)
        .and_then(|id| id.ok_or_else(|| "intake placeholder delivery was skipped".to_string()))
}

pub async fn send_outbound_message(
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    content: &str,
    agent_text: bool,
) -> Result<MessageId, String> {
    let client = SerenityOutboundClient::new(http, shared, agent_text);
    let msg = gateway_outbound_message(channel_id, content);
    outbound_delivery_error(deliver_outbound(&client, shared_outbound_deduper(), msg).await)?
        .ok_or_else(|| "message delivery was skipped".to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClassifiedOutboundPostError {
    Transient(String),
    Permanent(String),
}

fn classify_terminal_post_result(result: &DeliveryResult) -> Option<ClassifiedOutboundPostError> {
    match result {
        DeliveryResult::TransientFailure { reason } => {
            Some(ClassifiedOutboundPostError::Transient(reason.clone()))
        }
        DeliveryResult::PermanentFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason } => {
            Some(ClassifiedOutboundPostError::Permanent(reason.clone()))
        }
        DeliveryResult::Skip { reason } => {
            Some(ClassifiedOutboundPostError::Transient(reason.clone()))
        }
        _ => None,
    }
}

pub async fn send_outbound_message_with_nonce_classified(
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    content: &str,
    nonce: &str,
) -> Result<MessageId, ClassifiedOutboundPostError> {
    let client = SerenityOutboundClient::new(http, shared, false);
    let msg = task_card_outbound_message(channel_id, content, nonce);
    let result = deliver_outbound(&client, shared_outbound_deduper(), msg).await;
    if let Some(error) = classify_terminal_post_result(&result) {
        return Err(error);
    }
    match result {
        committed => outbound_delivery_error(committed)
            .map_err(ClassifiedOutboundPostError::Transient)?
            .ok_or_else(|| {
                ClassifiedOutboundPostError::Transient(
                    "message delivery was skipped without an authoritative rejection".to_string(),
                )
            }),
    }
}

#[cfg(test)]
mod classified_post_tests {
    use super::*;
    use crate::domain::outbound::port::{
        DiscordOutboundClient, DispatchMessagePostError, DispatchMessagePostErrorKind,
    };
    use crate::services::discord::outbound::OutboundDeduper;

    #[tokio::test]
    async fn zero_channel_nonce_post_returns_error_before_http() {
        use crate::services::discord::outbound::raw_output::tests as fixture;
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let mock = fixture::Mock::start(vec![fixture::message(9001)]).await;
        let client = SerenityOutboundClient::new(
            Arc::new(fixture::client(&mock)),
            crate::services::discord::make_shared_data_for_tests_with_storage(None),
            false,
        );
        let error = await_within(
            client.post_message_with_nonce("0", "body", "nonce"),
            WAIT_CAP,
        )
        .await
        .expect_err("zero channel IDs must be rejected");

        assert_eq!(error.kind(), DispatchMessagePostErrorKind::Other);
        assert_eq!(error.http_status(), None);
        assert!(mock.requests().is_empty());
    }

    struct FailingPostClient {
        status: Option<reqwest::StatusCode>,
    }

    impl DiscordOutboundClient for FailingPostClient {
        async fn post_message(
            &self,
            _target_channel: &str,
            _content: &str,
        ) -> Result<String, DispatchMessagePostError> {
            Err(match self.status {
                Some(status) => DispatchMessagePostError::http(
                    DispatchMessagePostErrorKind::Other,
                    status,
                    None,
                    format!("mock Discord POST {status}"),
                ),
                None => DispatchMessagePostError::new(
                    DispatchMessagePostErrorKind::Other,
                    "mock Discord transport failure".to_string(),
                ),
            })
        }
    }

    async fn production_card_post_class(
        status: Option<reqwest::StatusCode>,
    ) -> ClassifiedOutboundPostError {
        let result = deliver_outbound(
            &FailingPostClient { status },
            &OutboundDeduper::new(),
            task_card_outbound_message(ChannelId::new(4055), "task card", "adktest4055"),
        )
        .await;
        classify_terminal_post_result(&result).expect("failed POST must remain classified")
    }

    #[tokio::test]
    async fn production_card_post_preserves_transient_500_503_and_transport_vs_permanent_403() {
        for status in [
            Some(reqwest::StatusCode::INTERNAL_SERVER_ERROR),
            Some(reqwest::StatusCode::SERVICE_UNAVAILABLE),
            None,
        ] {
            assert!(matches!(
                production_card_post_class(status).await,
                ClassifiedOutboundPostError::Transient(_)
            ));
        }
        assert!(matches!(
            production_card_post_class(Some(reqwest::StatusCode::FORBIDDEN)).await,
            ClassifiedOutboundPostError::Permanent(_)
        ));
    }

    #[test]
    fn authoritative_card_post_rejection_stays_permanent() {
        let result = DeliveryResult::PermanentFailure {
            reason: "Discord rejected task card POST with 403".to_string(),
        };
        assert_eq!(
            classify_terminal_post_result(&result),
            Some(ClassifiedOutboundPostError::Permanent(
                "Discord rejected task card POST with 403".to_string()
            ))
        );
        assert_eq!(
            classify_terminal_post_result(&DeliveryResult::Skip {
                reason: "in flight".to_string(),
            }),
            Some(ClassifiedOutboundPostError::Transient(
                "in flight".to_string()
            ))
        );
    }
}

#[derive(Debug)]
pub enum ClassifiedOutboundEditError {
    ConfirmedMissing(String),
    Other(String),
}

fn classify_outbound_edit_result(
    result: DeliveryResult,
) -> Result<(), ClassifiedOutboundEditError> {
    match result {
        DeliveryResult::Sent { .. }
        | DeliveryResult::Fallback { .. }
        | DeliveryResult::Duplicate { .. } => Ok(()),
        DeliveryResult::ConfirmedMissing { reason } => {
            Err(ClassifiedOutboundEditError::ConfirmedMissing(reason))
        }
        DeliveryResult::Skip { reason }
        | DeliveryResult::TransientFailure { reason }
        | DeliveryResult::PermanentFailure { reason } => {
            Err(ClassifiedOutboundEditError::Other(reason))
        }
    }
}

impl std::fmt::Display for ClassifiedOutboundEditError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfirmedMissing(error) | Self::Other(error) => formatter.write_str(error),
        }
    }
}

pub async fn edit_outbound_message_classified(
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    content: &str,
) -> Result<(), ClassifiedOutboundEditError> {
    let client = SerenityOutboundClient::new(http, shared, false);
    let msg = gateway_outbound_message(channel_id, content)
        .with_operation(OutboundOperation::Edit { message_id });
    classify_outbound_edit_result(deliver_outbound(&client, shared_outbound_deduper(), msg).await)
}

#[cfg(test)]
mod classified_edit_tests {
    use super::*;

    #[test]
    fn only_authoritative_missing_allows_placeholder_replacement_4888() {
        assert!(matches!(
            classify_outbound_edit_result(DeliveryResult::ConfirmedMissing {
                reason: "404 Unknown Message (10008)".to_string(),
            }),
            Err(ClassifiedOutboundEditError::ConfirmedMissing(_))
        ));
        for result in [
            DeliveryResult::TransientFailure {
                reason: "429 rate limited".to_string(),
            },
            DeliveryResult::TransientFailure {
                reason: "500 server error".to_string(),
            },
            DeliveryResult::TransientFailure {
                reason: "503 unavailable".to_string(),
            },
            DeliveryResult::TransientFailure {
                reason: "network timeout".to_string(),
            },
            DeliveryResult::PermanentFailure {
                reason: "403 forbidden".to_string(),
            },
        ] {
            assert!(matches!(
                classify_outbound_edit_result(result),
                Err(ClassifiedOutboundEditError::Other(_))
            ));
        }
    }
}

pub(super) fn outbound_delivery_error(result: DeliveryResult) -> Result<Option<MessageId>, String> {
    match result {
        DeliveryResult::Sent { messages, .. } => first_raw_message_id(&messages)
            .map(|message_id| parse_message_id(&message_id))
            .transpose(),
        DeliveryResult::Fallback {
            messages,
            fallback_used,
            ..
        } => {
            let message_id = first_raw_message_id(&messages).unwrap_or_default();
            tracing::info!(
                delivery_status = "fallback",
                fallback_kind = ?fallback_used,
                message_id,
                "[discord] outbound delivery used fallback"
            );
            parse_message_id(&message_id).map(Some)
        }
        DeliveryResult::Duplicate {
            existing_messages, ..
        } => {
            let message_id = first_raw_message_id(&existing_messages);
            tracing::info!(
                delivery_status = "duplicate",
                ?message_id,
                "[discord] outbound delivery deduplicated"
            );
            match message_id {
                Some(message_id) => parse_message_id(&message_id).map(Some),
                None => Ok(None),
            }
        }
        DeliveryResult::Skip { reason } => {
            tracing::info!(
                delivery_status = "skip",
                reason,
                "[discord] outbound delivery skipped"
            );
            Ok(None)
        }
        DeliveryResult::TransientFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason }
        | DeliveryResult::PermanentFailure { reason } => Err(reason),
    }
}

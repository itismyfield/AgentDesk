use super::*;
use crate::services::discord::outbound::outbound_fingerprint;
use crate::services::discord::outbound::send_gate::wire_support::{
    WirePayload, client, deliver_options_on_wire,
};
use serde_json::Value;
use std::sync::Arc;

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
                source: "headless_turn",
                summary,
                delivery_id: nonce.then_some(ManualOutboundDeliveryId {
                    correlation_id: "message_outbox:headless_turn:test:channel:7001",
                    semantic_event_id: "message_outbox:41:deliver",
                }),
                headless_nonce_enabled: nonce,
                attachment: None,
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
async fn plain_wire_allowed_mentions_preserve_users() {
    let payloads = text_mentions_on_wire(MENTION_CONTENT, "notify", None, false).await;
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0].0["content"], MENTION_CONTENT);
    assert!(payloads[0].0.get("nonce").is_none());
    assert_user_only_mentions(&payloads[0].0);
}

#[tokio::test]
async fn nonce_wire_allowed_mentions_preserve_users_and_nonce() {
    let payloads = text_mentions_on_wire(MENTION_CONTENT, "notify", None, true).await;
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0].0["content"], MENTION_CONTENT);
    assert_eq!(
        payloads[0].0["nonce"],
        outbound_fingerprint(&["headless-message-outbox-delivery", "41"])
    );
    assert_eq!(payloads[0].0["enforce_nonce"], true);
    assert_user_only_mentions(&payloads[0].0);
}

#[tokio::test]
async fn chunked_wire_allowed_mentions_preserve_users_in_every_request() {
    let content = format!("{MENTION_CONTENT}\n").repeat(100);
    let payloads = text_mentions_on_wire(&content, "notify", None, false).await;
    let expected = split_message(&content);
    assert!(payloads.len() > 1);
    assert_eq!(payloads.len(), expected.len());
    for ((payload, _), chunk) in payloads.iter().zip(expected) {
        assert_eq!(payload["content"], chunk);
        assert_user_only_mentions(payload);
    }
}

#[tokio::test]
async fn text_attachment_wire_allowed_mentions_preserve_summary_users() {
    let content = MENTION_CONTENT.repeat(100);
    let payloads = text_mentions_on_wire(&content, "announce", Some(MENTION_CONTENT), false).await;
    assert_eq!(payloads.len(), 1);
    let (payload, body) = &payloads[0];
    assert_user_only_mentions(payload);
    assert_eq!(payload["attachments"].as_array().unwrap().len(), 1);
    assert!(String::from_utf8_lossy(body).contains("name=\"payload_json\""));
    assert!(
        body.windows(content.len())
            .any(|bytes| bytes == content.as_bytes())
    );
}

#[tokio::test]
async fn image_wire_allowed_mentions_preserve_users_and_scheduled_nonce() {
    let options = super::super::send_gate::ManualOutboundOptions {
        trusted_internal_outbox: true,
        image_attachment: Some(Arc::new(
            crate::services::message_outbox::StoredOutboxAttachment {
                filename: "image.png".into(),
                content_type: "image/png".into(),
                data: b"image bytes".to_vec(),
            },
        )),
        ..Default::default()
    };
    let (status, body, payloads) = deliver_options_on_wire(
        options,
        MENTION_CONTENT,
        "message_outbox:scheduled_message:test:channel:7001",
        "message_outbox:41:deliver",
    )
    .await;
    assert_eq!(status, "200 OK", "wire delivery failed: {body}");
    assert_eq!(payloads.len(), 1);
    let (payload, body) = &payloads[0];
    assert_eq!(payload["content"], MENTION_CONTENT);
    assert_eq!(
        payload["nonce"],
        outbound_fingerprint(&["scheduled-image-message-outbox-delivery", "41"])
    );
    assert_eq!(payload["enforce_nonce"], true);
    assert_eq!(payload["attachments"].as_array().unwrap().len(), 1);
    assert!(String::from_utf8_lossy(body).contains("name=\"payload_json\""));
    assert_user_only_mentions(payload);
}

async fn send_image(
    client: &SerenityManualOutboundClient,
    dedup: &OutboundDeduper,
    image: crate::services::message_outbox::OutboxAttachment<'_>,
    correlation: &str,
    semantic: &str,
) -> (&'static str, String) {
    let options = super::super::send_gate::ManualOutboundOptions {
        trusted_internal_outbox: true,
        image_attachment: Some(Arc::new(
            crate::services::message_outbox::StoredOutboxAttachment {
                filename: image.filename.to_owned(),
                content_type: image.content_type.to_owned(),
                data: image.data.to_vec(),
            },
        )),
        ..Default::default()
    };
    send_authorized_manual_message(
        client,
        dedup,
        ResolvedManualMessage {
            channel_id_raw: 7001,
            target: "channel:7001",
            pg_pool: None,
            record_transcript: false,
            transcript_source_label: None,
            notification: ManualNotification {
                channel_id: "7001",
                content: "image body 한국어",
                bot: "notify",
                source: "scheduled_message",
                summary: None,
                delivery_id: Some(ManualOutboundDeliveryId {
                    correlation_id: correlation,
                    semantic_event_id: semantic,
                }),
                headless_nonce_enabled: false,
                attachment: None,
            },
        },
        &options,
    )
    .await
}

#[tokio::test]
async fn binary_wire_nonce_dedupes_retries_across_process_memory_loss() {
    let (state, client, task) = client().await;
    let data = b"\x89PNG\r\n\x1a\n\0\xffexact upload bytes";
    let image = crate::services::message_outbox::OutboxAttachment {
        filename: "image.png",
        content_type: "image/png",
        data,
    };
    let mut ids = Vec::new();
    for (correlation, semantic) in [
        (
            "message_outbox:scheduled_message:first:channel:7001",
            "message_outbox:41:deliver",
        ),
        (
            "message_outbox:scheduled_message:retry:channel:7001",
            "message_outbox:041:deliver",
        ),
        (
            "message_outbox:scheduled_message:next:channel:7001",
            "message_outbox:42:deliver",
        ),
    ] {
        // A new in-memory deduper models a process restart or a lost HTTP receipt.
        let (status, body) = send_image(
            &client,
            &OutboundDeduper::new(),
            image,
            correlation,
            semantic,
        )
        .await;
        assert_eq!(status, "200 OK", "wire delivery failed: {body}");
        ids.push(serde_json::from_str::<Value>(&body).unwrap()["message_id"].clone());
    }
    let payloads = state.payloads.lock().unwrap();
    assert_eq!(payloads.len(), 3, "all retry attempts must reach the wire");
    let expected = crate::services::discord::outbound::outbound_fingerprint(&[
        "scheduled-image-message-outbox-delivery",
        "41",
    ]);
    assert_eq!(
        payloads[0].0["nonce"], expected,
        "binary upload must connect the durable outbox nonce"
    );
    assert_eq!(payloads[1].0["nonce"], expected);
    assert_ne!(payloads[2].0["nonce"], expected);
    for (payload, body) in payloads.iter() {
        assert_eq!(
            payload["enforce_nonce"], true,
            "retry dedupe must be enforced at Discord"
        );
        assert_eq!(payload["content"], "image body 한국어");
        assert!(
            body.windows(data.len()).any(|v| v == data),
            "multipart upload must preserve binary bytes"
        );
        assert!(String::from_utf8_lossy(body).contains("filename=\"image.png\""));
        assert!(String::from_utf8_lossy(body).contains("image/png"));
    }
    assert_eq!(
        ids[0], ids[1],
        "a restarted worker must not create a second Discord message"
    );
    assert_ne!(ids[0], ids[2]);
    assert_eq!(state.messages.lock().unwrap().len(), 2);
    task.abort();
}

#[tokio::test]
async fn manual_text_compatibility_wrapper_keeps_wire_bytes() {
    let (state, client, task) = client().await;
    let dedup = OutboundDeduper::new();
    let (status, _) = send_resolved_manual_message_with_client(
        &client,
        &dedup,
        7001,
        "channel:7001",
        "text 한국어",
        "scheduled_message",
        "notify",
        None,
        None,
        None,
        false,
        None,
        false,
    )
    .await;
    assert_eq!(status, "200 OK");
    let (status, _) = send_authorized_manual_message(
        &client,
        &dedup,
        ResolvedManualMessage {
            channel_id_raw: 7001,
            target: "channel:7001",
            pg_pool: None,
            record_transcript: false,
            transcript_source_label: None,
            notification: ManualNotification {
                channel_id: "7001",
                content: "text 한국어",
                bot: "notify",
                source: "scheduled_message",
                summary: None,
                delivery_id: None,
                headless_nonce_enabled: false,
                attachment: None,
            },
        },
        &super::super::send_gate::ManualOutboundOptions::default(),
    )
    .await;
    assert_eq!(status, "200 OK");
    let payloads = state.payloads.lock().unwrap();
    assert_eq!(payloads.len(), 2);
    assert_eq!(
        payloads[0].1, payloads[1].1,
        "legacy manual API must produce identical text-only request bytes"
    );
    assert!(payloads[0].0.get("nonce").is_none());
    assert_eq!(payloads[0].0["enforce_nonce"], false);
    task.abort();
}

#[tokio::test]
async fn image_without_durable_identity_never_falls_back_to_text() {
    let client = super::discord_units_tests::MockManualOutboundClient::default();
    let data = b"image";
    let result = deliver_manual_notification(
        &client,
        &OutboundDeduper::new(),
        ManualNotification {
            channel_id: "7001",
            content: "text",
            bot: "notify",
            source: "scheduled_message",
            summary: None,
            delivery_id: None,
            headless_nonce_enabled: false,
            attachment: Some(crate::services::message_outbox::OutboxAttachment {
                filename: "image.png",
                content_type: "image/png",
                data,
            }),
        },
    )
    .await;
    assert!(matches!(result, ManualDeliveryOutcome::Failed { .. }));
    assert!(
        client.posts.lock().unwrap().is_empty(),
        "invalid image identity must make zero text sends"
    );
}

#[tokio::test]
async fn lost_binary_receipt_retries_with_same_nonce_and_reservation() {
    let (state, client, task) = client().await;
    state
        .lose_next_receipt
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let image = crate::services::message_outbox::OutboxAttachment {
        filename: "image.png",
        content_type: "image/png",
        data: b"binary retry bytes",
    };
    let dedup = OutboundDeduper::new();
    let correlation = "message_outbox:scheduled_message:retry:channel:7001";
    let semantic = "message_outbox:99:deliver";
    let failed = send_image(&client, &dedup, image, correlation, semantic).await;
    assert_eq!(
        failed.0, "500 Internal Server Error",
        "the lost receipt must really fail the first attempt"
    );
    let retried = send_image(&client, &dedup, image, correlation, semantic).await;
    assert_eq!(
        retried.0, "200 OK",
        "failed in-memory reservation must permit retry"
    );
    let payloads = state.payloads.lock().unwrap();
    assert_eq!(
        payloads.len(),
        2,
        "retry must actually reach binary upload again"
    );
    assert_eq!(payloads[0].0["nonce"], payloads[1].0["nonce"]);
    assert_eq!(
        state.messages.lock().unwrap().len(),
        1,
        "Discord nonce must reuse the accepted message after a lost receipt"
    );
    task.abort();
}

#[tokio::test]
async fn invalid_binary_preflight_returns_400_without_upload() {
    for content in [String::new(), "😀".repeat(1001)] {
        let options = super::super::send_gate::ManualOutboundOptions {
            trusted_internal_outbox: true,
            image_attachment: Some(Arc::new(
                crate::services::message_outbox::StoredOutboxAttachment {
                    filename: "image.png".into(),
                    content_type: "image/png".into(),
                    data: b"image".to_vec(),
                },
            )),
            ..Default::default()
        };
        let (status, _, payloads) = deliver_options_on_wire(
            options,
            &content,
            "message_outbox:scheduled_message:test:channel:7001",
            "message_outbox:45:deliver",
        )
        .await;
        assert_eq!(
            status, "400 Bad Request",
            "invalid image preflight must be a permanent error"
        );
        assert!(
            payloads.is_empty(),
            "invalid image must make zero HTTP posts"
        );
    }
}

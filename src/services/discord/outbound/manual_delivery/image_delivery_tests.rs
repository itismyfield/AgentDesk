use super::*;
use crate::services::discord::outbound::outbound_fingerprint;
use crate::services::discord::outbound::send_gate::wire_support::{
    client, deliver_options_on_wire,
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

#[tokio::test]
async fn image_wire_allowed_mentions_preserve_users_and_outbox_nonce() {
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
        "message_outbox:headless_turn:test:channel:7001",
        "message_outbox:41:deliver",
    )
    .await;
    assert_eq!(status, "200 OK", "wire delivery failed: {body}");
    assert_eq!(payloads.len(), 1);
    let (payload, body) = &payloads[0];
    assert_eq!(payload["content"], MENTION_CONTENT);
    assert_eq!(
        payload["nonce"],
        outbound_fingerprint(&["image-message-outbox-delivery", "41"])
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
                source: "headless_turn",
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
            "message_outbox:headless_turn:first:channel:7001",
            "message_outbox:41:deliver",
        ),
        (
            "message_outbox:headless_turn:retry:channel:7001",
            "message_outbox:041:deliver",
        ),
        (
            "message_outbox:headless_turn:next:channel:7001",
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
        "image-message-outbox-delivery",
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
            "message_outbox:headless_turn:test:channel:7001",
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

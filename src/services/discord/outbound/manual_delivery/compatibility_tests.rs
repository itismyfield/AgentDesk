use super::*;

use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct MockManualOutboundClient {
    stall_and_fail_second: bool,
    posts: Arc<Mutex<Vec<String>>>,
    post_targets: Arc<Mutex<Vec<String>>>,
    dm_resolutions: Arc<Mutex<Vec<String>>>,
}

impl DiscordOutboundClient for MockManualOutboundClient {
    async fn post_message(
        &self,
        target_channel: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let attempt = {
            let mut posts = self.posts.lock().unwrap();
            self.post_targets
                .lock()
                .unwrap()
                .push(target_channel.to_string());
            posts.push(content.to_string());
            posts.len()
        };
        if self.stall_and_fail_second && attempt == 2 {
            tokio::time::sleep(std::time::Duration::from_secs(6)).await;
            return Err(DispatchMessagePostError::new(
                DispatchMessagePostErrorKind::Other,
                "second post failed".into(),
            ));
        }
        Ok(format!("message-{attempt}"))
    }

    async fn resolve_dm_channel(&self, user_id: &str) -> Result<String, DispatchMessagePostError> {
        self.dm_resolutions
            .lock()
            .unwrap()
            .push(user_id.to_string());
        Ok("9876".to_string())
    }
}

impl ManualOutboundClient for MockManualOutboundClient {
    async fn post_text_attachment(
        &self,
        _target_channel: &str,
        _content: &str,
        _summary: Option<&str>,
    ) -> Result<String, DispatchMessagePostError> {
        Ok("attachment-message-1".to_string())
    }
}

#[tokio::test]
async fn manual_reservation_replays_first_receipt_before_dm_retry() {
    let client = MockManualOutboundClient::default();
    let dedup = OutboundDeduper::new();
    let id = ManualOutboundDeliveryId {
        correlation_id: "manual:42",
        semantic_event_id: "delivery:1",
    };
    let retry = "x".repeat(DISCORD_HARD_LIMIT_CHARS + 1);
    let send = |content| {
        deliver_manual_dm_notification(&client, &dedup, 42, content, "announce", None, Some(id))
    };
    let ManualDeliveryOutcome::Sent {
        message_id,
        delivery: None,
    } = send("hello").await
    else {
        panic!("expected an initial DM receipt");
    };
    assert_eq!(message_id, "message-1");
    let duplicate = ManualDeliveryOutcome::Sent {
        message_id,
        delivery: Some("duplicate"),
    };
    assert_eq!(send("hello").await, duplicate);
    assert_eq!(send(&retry).await.failure_status(), "409 Conflict");
    assert_eq!(*client.dm_resolutions.lock().unwrap(), ["42"]);
    assert_eq!(*client.posts.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn manual_same_delivery_id_different_target_channel_does_not_dedupe() {
    for (correlation_id, first, second) in [
        (
            "manual:9000:utt-cross-target",
            ("9000", "announce", "transcript"),
            ("9001", "announce", "transcript"),
        ),
        (
            "manual:9000:utt-cross-bot",
            ("9000", "notify", "notify payload"),
            ("9000", "announce", "transcript"),
        ),
    ] {
        let client = MockManualOutboundClient::default();
        let dedup = OutboundDeduper::new();
        let delivery_id = ManualOutboundDeliveryId {
            correlation_id,
            semantic_event_id: "deliver:1",
        };
        for ((channel_id, bot, content), message_id) in
            [(first, "message-1"), (second, "message-2")]
        {
            let outcome = deliver_manual_notification(
                &client,
                &dedup,
                ManualNotification {
                    channel_id,
                    content,
                    bot,
                    source: "manual_test",
                    summary: None,
                    delivery_id: Some(delivery_id),
                    headless_nonce_enabled: false,
                    attachment: None,
                },
            )
            .await;
            assert_eq!(
                outcome,
                ManualDeliveryOutcome::Sent {
                    message_id: message_id.into(),
                    delivery: None
                },
                "{correlation_id}"
            );
        }
        assert_eq!(client.posts.lock().unwrap().len(), 2);
        let targets = client.post_targets.lock().unwrap();
        assert_eq!(
            targets.as_slice(),
            [first.0.to_string(), second.0.to_string()]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn manual_chunk_retry_requires_receipts_and_resumes_after_last_ack() {
    let client = MockManualOutboundClient {
        stall_and_fail_second: true,
        ..Default::default()
    };
    let dedup = OutboundDeduper::new();
    let content = "x".repeat(DISCORD_HARD_LIMIT_CHARS + 1);
    let changed = "y".repeat(content.len());
    let id = ManualOutboundDeliveryId {
        correlation_id: "cli:send",
        semantic_event_id: "notice",
    };
    let plan = ManualNotification {
        channel_id: "123",
        content: &content,
        bot: "notify",
        source: "system",
        summary: None,
        delivery_id: Some(id),
        headless_nonce_enabled: false,
        attachment: None,
    };
    let altered = ManualNotification {
        content: &changed,
        ..plan
    };
    let send = |notification| {
        send_resolved_manual_message(
            &client,
            &dedup,
            ResolvedManualMessage {
                channel_id_raw: 123,
                target: "channel:123",
                notification,
                pg_pool: None,
                record_transcript: false,
                transcript_source_label: None,
            },
        )
    };
    let count = || client.posts.lock().unwrap().len();
    let (original, concurrent, in_flight) =
        tokio::join!(biased; send(plan), send(plan), send(altered));
    assert_eq!(original.0, "500 Internal Server Error");
    assert!(original.1.contains("second post failed"));
    assert_eq!(concurrent.0, "500 Internal Server Error");
    assert!(concurrent.1.contains("in_flight"));
    let during = (in_flight.0, count());
    let partial = (send(altered).await.0, count());
    for _ in 0..2 {
        let (status, body) = send(plan).await;
        assert_eq!(status, "200 OK", "{body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["message_id"],
            "message-3"
        );
    }
    let completed = (send(altered).await.0, count());
    assert_eq!(
        [during, partial, completed],
        [
            ("409 Conflict", 2),
            ("409 Conflict", 2),
            ("409 Conflict", 3),
        ]
    );
    for changed in [
        ManualNotification {
            source: "pipeline",
            ..plan
        },
        ManualNotification {
            summary: Some("brief"),
            ..plan
        },
    ] {
        assert_eq!(send(changed).await.0, "409 Conflict");
        assert_eq!(count(), 3);
    }
    let other = ManualOutboundDeliveryId {
        semantic_event_id: "another",
        ..id
    };
    assert_eq!(
        send(ManualNotification {
            delivery_id: Some(other),
            ..plan
        })
        .await
        .0,
        "200 OK"
    );
    let posts = client.posts.lock().unwrap();
    assert_eq!(posts.len(), 5);
    assert_eq!(posts[1], posts[2]);
    assert_eq!(format!("{}{}", posts[0], posts[2]), content);
    assert_eq!(posts[3..].concat(), content);
}

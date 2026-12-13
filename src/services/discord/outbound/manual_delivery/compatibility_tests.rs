use super::*;

use super::discord_units_tests::MockManualOutboundClient;

#[test]
fn synthetic_routine_pair_is_complete_and_message_id_deterministic() {
    let first =
        synthetic_routine_pair(42, "message-7", "posted briefing", Some("morning-briefing"));
    let retry =
        synthetic_routine_pair(42, "message-7", "posted briefing", Some("morning-briefing"));

    assert_eq!(first.0, "manual-discord:42:message-7");
    assert_eq!(first.0, retry.0);
    assert_eq!(first.1, "(routine morning-briefing posted)");
    assert!(!first.1.trim().is_empty());
    assert_eq!(first.2, "posted briefing");
    assert!(!first.2.trim().is_empty());
}

// Contract: a custody notice for a DM under a long runtime root is one post from the provider
// bot that keeps the fixed line, the episode id and the failed-copy line.
#[tokio::test]
async fn a_custody_notice_under_a_long_root_is_one_provider_bot_post() {
    let (client, root) = (MockManualOutboundClient::default(), "r".repeat(3000));
    let dir = std::path::Path::new("/")
        .join(root)
        .join("discord_custody/claude");
    let dir = dir.join("e".repeat(64));
    let text = crate::services::discord::inflight::custody_notice_text(&dir, "claude");
    let (dedup, source) = (OutboundDeduper::new(), "boot_custody_notice");
    deliver_manual_notification(
        &client,
        &dedup,
        super::ManualNotification {
            channel_id: "5998091",
            content: &text,
            bot: "claude",
            source,
            summary: None,
            delivery_id: None,
            headless_nonce_enabled: false,
            attachment: None,
        },
    )
    .await;
    let (posts, episode) = (client.posts.lock().unwrap().clone(), "e".repeat(64));
    let kept = ["재시작으로 이 턴 출력 일부가", &episode, "보존 실패"];
    assert_eq!(posts.len(), 1);
    assert!(kept.iter().all(|line| posts[0].contains(line)), "{posts:?}");
}

#[tokio::test]
async fn manual_dm_notification_uses_v3_dm_target_and_dedupes_before_resolve() {
    let client = MockManualOutboundClient::default();
    let dedup = OutboundDeduper::new();
    let delivery_id = ManualOutboundDeliveryId {
        correlation_id: "senddm:42",
        semantic_event_id: "senddm:42:hello",
    };

    let first = deliver_manual_dm_notification(
        &client,
        &dedup,
        42,
        "hello",
        "announce",
        None,
        Some(delivery_id),
    )
    .await;
    let second = deliver_manual_dm_notification(
        &client,
        &dedup,
        42,
        "hello",
        "announce",
        None,
        Some(delivery_id),
    )
    .await;

    assert_eq!(
        first,
        ManualDeliveryOutcome::Sent {
            message_id: "message-1".to_string(),
            delivery: None
        }
    );
    assert_eq!(
        second,
        ManualDeliveryOutcome::Sent {
            message_id: "message-1".to_string(),
            delivery: Some("duplicate")
        }
    );
    assert_eq!(
        client.dm_resolutions.lock().unwrap().clone(),
        vec!["42".to_string()]
    );
    assert_eq!(
        client.post_targets.lock().unwrap().clone(),
        vec!["9876".to_string()]
    );
    assert_eq!(
        client.posts.lock().unwrap().clone(),
        vec!["hello".to_string()]
    );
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
    // The dedupe key includes the resolved target channel, so the same delivery id
    // sent to another channel is a new delivery.
    let client = MockManualOutboundClient::default();
    let dedup = OutboundDeduper::new();
    let delivery_id = ManualOutboundDeliveryId {
        correlation_id: "manual:9000:utt-cross-target",
        semantic_event_id: "deliver:1",
    };

    let to_channel_a = deliver_manual_notification(
        &client,
        &dedup,
        super::ManualNotification {
            channel_id: "9000",
            content: "transcript",
            bot: "announce",
            source: "manual_test",
            summary: None,
            delivery_id: Some(delivery_id),
            headless_nonce_enabled: false,
            attachment: None,
        },
    )
    .await;
    let to_channel_b = deliver_manual_notification(
        &client,
        &dedup,
        super::ManualNotification {
            channel_id: "9001",
            content: "transcript",
            bot: "announce",
            source: "manual_test",
            summary: None,
            delivery_id: Some(delivery_id),
            headless_nonce_enabled: false,
            attachment: None,
        },
    )
    .await;

    assert_eq!(
        to_channel_a,
        ManualDeliveryOutcome::Sent {
            message_id: "message-1".to_string(),
            delivery: None,
        }
    );
    assert_eq!(
        to_channel_b,
        ManualDeliveryOutcome::Sent {
            message_id: "message-2".to_string(),
            delivery: None,
        }
    );
    assert_eq!(client.posts.lock().unwrap().len(), 2);
    assert_eq!(
        client.post_targets.lock().unwrap().clone(),
        vec!["9000".to_string(), "9001".to_string()]
    );
}

#[tokio::test]
async fn manual_same_delivery_id_different_bot_does_not_dedupe() {
    // The dedupe key includes the producer bot, so one bot's delivery id cannot
    // suppress another bot's send.
    let client = MockManualOutboundClient::default();
    let dedup = OutboundDeduper::new();
    let delivery_id = ManualOutboundDeliveryId {
        correlation_id: "manual:9000:utt-cross-bot",
        semantic_event_id: "deliver:1",
    };

    let from_notify = deliver_manual_notification(
        &client,
        &dedup,
        super::ManualNotification {
            channel_id: "9000",
            content: "notify payload",
            bot: "notify",
            source: "manual_test",
            summary: None,
            delivery_id: Some(delivery_id),
            headless_nonce_enabled: false,
            attachment: None,
        },
    )
    .await;
    let from_announce = deliver_manual_notification(
        &client,
        &dedup,
        super::ManualNotification {
            channel_id: "9000",
            content: "transcript",
            bot: "announce",
            source: "manual_test",
            summary: None,
            delivery_id: Some(delivery_id),
            headless_nonce_enabled: false,
            attachment: None,
        },
    )
    .await;

    assert_eq!(
        from_notify,
        ManualDeliveryOutcome::Sent {
            message_id: "message-1".to_string(),
            delivery: None,
        }
    );
    assert_eq!(
        from_announce,
        ManualDeliveryOutcome::Sent {
            message_id: "message-2".to_string(),
            delivery: None,
        }
    );
    assert_eq!(client.posts.lock().unwrap().len(), 2);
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

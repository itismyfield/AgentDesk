use std::borrow::Cow;
use std::time::Duration;

use super::message::{DiscordOutboundMessage, OutboundOperation, outbound_channel_id};
use super::policy::LengthStrategy;
use super::transport::{OutboundDedupClaim, OutboundDedupWait, OutboundDeduper};
use crate::domain::outbound::policy::DISCORD_MESSAGE_HARD_LIMIT_CHARS as DISCORD_HARD_LIMIT_CHARS;
use crate::domain::outbound::port::{DiscordOutboundClient, DispatchMessagePostError};
use crate::domain::outbound::result::{DeliveredMessage, DeliveryResult, FallbackUsed};
use crate::services::discord::formatting::{
    byte_index_at_discord_message_units, discord_message_units,
};

const DISCORD_SAFE_LIMIT_CHARS: usize = 1900;

pub async fn deliver_outbound<C: DiscordOutboundClient>(
    client: &C,
    dedup: &OutboundDeduper,
    message: DiscordOutboundMessage,
) -> DeliveryResult {
    let dedup_key = message.dedup_key();
    let reservation = if message.policy.idempotent {
        let key = serde_json::to_string(&dedup_key).unwrap_or_else(|_| format!("{dedup_key:?}"));
        loop {
            let stored = match dedup.reserve(&key) {
                OutboundDedupClaim::Reserved(reservation) => break Some(reservation),
                OutboundDedupClaim::Duplicate(stored) => stored,
                OutboundDedupClaim::InFlight(pending) => {
                    match pending.wait_for_delivery(Duration::from_secs(5)).await {
                        OutboundDedupWait::Released => continue,
                        OutboundDedupWait::Delivered(stored) => stored,
                        OutboundDedupWait::TimedOut => {
                            return DeliveryResult::Skip {
                                reason: "outbound delivery already in flight".into(),
                            };
                        }
                    }
                }
            };
            return match serde_json::from_str(&stored) {
                Ok(existing_messages) => DeliveryResult::Duplicate {
                    dedup_key,
                    existing_messages,
                },
                Err(error) => DeliveryResult::PermanentFailure {
                    reason: format!("invalid outbound delivery receipt: {error}"),
                },
            };
        }
    } else {
        None
    };
    let primary = match message.policy.length_strategy {
        LengthStrategy::Compact => truncate_with_marker(&message.content),
        LengthStrategy::RejectOverLimit => {
            let units = discord_message_units(&message.content);
            if units > DISCORD_HARD_LIMIT_CHARS {
                return DeliveryResult::PermanentFailure {
                    reason: format!(
                        "content length {units} exceeds inline limit {DISCORD_HARD_LIMIT_CHARS} (RejectOverLimit)"
                    ),
                };
            }
            Cow::Borrowed(message.content.as_str())
        }
    };
    let mut fallback = matches!(&primary, Cow::Owned(_))
        .then_some((FallbackUsed::LengthCompacted, "LengthCompacted"));
    let channel = message.target.get().to_string();
    let raw = match send_content(client, &message, &channel, &primary).await {
        Ok(raw) => raw,
        Err(error)
            if matches!(message.operation, OutboundOperation::Edit { .. })
                && error.http_status() == Some(reqwest::StatusCode::NOT_FOUND)
                && error.discord_error_code() == Some(10_008) =>
        {
            return DeliveryResult::ConfirmedMissing {
                reason: error.to_string(),
            };
        }
        Err(error) if error.is_length_error() => {
            let Some(summary) = message
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return post_failure_result(error);
            };
            let summary = truncate_with_marker(summary);
            fallback = Some((
                FallbackUsed::MinimalFallback,
                "primary delivery hit Discord length limit; minimal fallback posted",
            ));
            match send_content(client, &message, &channel, &summary).await {
                Ok(raw) => raw,
                Err(error) => return post_failure_result(error),
            }
        }
        Err(error) => return post_failure_result(error),
    };
    let messages = vec![DeliveredMessage::single_raw(
        outbound_channel_id(message.target),
        raw,
    )];
    if let Some(mut reservation) = reservation {
        reservation.record(&serde_json::to_string(&messages).unwrap_or_default());
    }
    match fallback {
        Some((fallback_used, reason)) => DeliveryResult::Fallback {
            dedup_key,
            messages,
            reason: reason.into(),
            fallback_used,
        },
        None => DeliveryResult::Sent {
            dedup_key,
            messages,
        },
    }
}

async fn send_content<C: DiscordOutboundClient>(
    client: &C,
    message: &DiscordOutboundMessage,
    channel: &str,
    content: &str,
) -> Result<String, DispatchMessagePostError> {
    let content = if content.trim().is_empty() {
        "\u{200B}"
    } else {
        content
    };
    if let OutboundOperation::Edit { message_id } = message.operation {
        return client
            .edit_message(channel, &message_id.get().to_string(), content)
            .await;
    }
    match (message.reference, message.create_nonce.as_deref()) {
        (Some(reference), Some(nonce)) => {
            client
                .post_message_with_reference_and_nonce(
                    channel,
                    content,
                    &reference.channel_id.get().to_string(),
                    &reference.message_id.get().to_string(),
                    nonce,
                )
                .await
        }
        (Some(reference), None) => {
            client
                .post_message_with_reference(
                    channel,
                    content,
                    &reference.channel_id.get().to_string(),
                    &reference.message_id.get().to_string(),
                )
                .await
        }
        (None, Some(nonce)) => {
            client
                .post_message_with_nonce(channel, content, nonce)
                .await
        }
        (None, None) => client.post_message(channel, content).await,
    }
}

fn post_failure_result(error: DispatchMessagePostError) -> DeliveryResult {
    let reason = error.to_string();
    if error.is_transient() {
        DeliveryResult::TransientFailure { reason }
    } else {
        DeliveryResult::PermanentFailure { reason }
    }
}

pub use crate::domain::outbound::result::first_raw_message_id;

pub(in crate::services::discord) fn delivery_raw_message_id(
    result: DeliveryResult,
) -> Result<Option<String>, String> {
    match result {
        DeliveryResult::Sent { messages, .. }
        | DeliveryResult::Fallback { messages, .. }
        | DeliveryResult::Duplicate {
            existing_messages: messages,
            ..
        } => Ok(first_raw_message_id(&messages)),
        DeliveryResult::Skip { .. } => Ok(None),
        DeliveryResult::TransientFailure { reason }
        | DeliveryResult::PermanentFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason } => Err(reason),
    }
}

fn truncate_with_marker(content: &str) -> Cow<'_, str> {
    if discord_message_units(content) <= DISCORD_SAFE_LIMIT_CHARS {
        return Cow::Borrowed(content);
    }
    const MARKER: &str = "\n\n[… truncated]";
    let content_budget = DISCORD_SAFE_LIMIT_CHARS - discord_message_units(MARKER);
    let boundary = byte_index_at_discord_message_units(content, content_budget);
    let cut = content[..boundary]
        .rfind('\n')
        .filter(|i| discord_message_units(&content[..*i]) >= content_budget.div_ceil(2))
        .unwrap_or(boundary);
    Cow::Owned(format!("{}{}", &content[..cut], MARKER))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::outbound::port::DispatchMessagePostErrorKind;
    use crate::services::discord::outbound::message::{
        DiscordOutboundMessage, OutboundReferenceContext,
    };
    use crate::services::discord::outbound::policy::DiscordOutboundPolicy;
    use poise::serenity_prelude::ChannelId;
    use serenity::model::id::MessageId;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct MockClient {
        posts: Arc<Mutex<Vec<(String, String)>>>,
        referenced_posts: Arc<Mutex<Vec<(String, String, String, String)>>>,
        referenced_nonce_posts: Arc<Mutex<Vec<(String, String, String, String, String)>>>,
        length_failures_remaining: Arc<Mutex<usize>>,
        send_failures_remaining: Arc<Mutex<usize>>,
        post_delay_ms: Arc<AtomicU64>,
    }

    impl MockClient {
        fn set_post_delay_ms(&self, delay_ms: u64) {
            self.post_delay_ms.store(delay_ms, Ordering::SeqCst);
        }

        fn fail_next_with_length(&self) {
            *self.length_failures_remaining.lock().unwrap() += 1;
        }

        fn fail_next_send(&self) {
            *self.send_failures_remaining.lock().unwrap() += 1;
        }

        fn posts(&self) -> Vec<(String, String)> {
            self.posts.lock().unwrap().clone()
        }

        fn referenced_posts(&self) -> Vec<(String, String, String, String)> {
            self.referenced_posts.lock().unwrap().clone()
        }

        fn referenced_nonce_posts(&self) -> Vec<(String, String, String, String, String)> {
            self.referenced_nonce_posts.lock().unwrap().clone()
        }
    }

    impl DiscordOutboundClient for MockClient {
        async fn post_message(
            &self,
            target_channel: &str,
            content: &str,
        ) -> Result<String, DispatchMessagePostError> {
            self.posts
                .lock()
                .unwrap()
                .push((target_channel.to_owned(), content.to_owned()));
            let post_delay_ms = self.post_delay_ms.load(Ordering::SeqCst);
            if post_delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(post_delay_ms)).await;
            }
            let mut failures = self.length_failures_remaining.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err(DispatchMessagePostError::new(
                    DispatchMessagePostErrorKind::MessageTooLong,
                    "mock length failure".into(),
                ));
            }
            drop(failures);
            let mut send_failures = self.send_failures_remaining.lock().unwrap();
            if *send_failures > 0 {
                *send_failures -= 1;
                return Err(DispatchMessagePostError::new(
                    DispatchMessagePostErrorKind::Other,
                    "mock transient send failure".into(),
                ));
            }
            Ok(format!("msg-{target_channel}-{}", content.chars().count()))
        }

        async fn post_message_with_reference(
            &self,
            target_channel: &str,
            content: &str,
            reference_channel: &str,
            reference_message: &str,
        ) -> Result<String, DispatchMessagePostError> {
            self.referenced_posts.lock().unwrap().push((
                target_channel.to_string(),
                content.to_string(),
                reference_channel.to_string(),
                reference_message.to_string(),
            ));
            Ok(format!(
                "msg-ref-{target_channel}-{reference_channel}-{reference_message}-{}",
                content.chars().count()
            ))
        }

        async fn post_message_with_reference_and_nonce(
            &self,
            target_channel: &str,
            content: &str,
            reference_channel: &str,
            reference_message: &str,
            nonce: &str,
        ) -> Result<String, DispatchMessagePostError> {
            self.referenced_nonce_posts.lock().unwrap().push((
                target_channel.to_string(),
                content.to_string(),
                reference_channel.to_string(),
                reference_message.to_string(),
                nonce.to_string(),
            ));
            Ok(format!(
                "msg-ref-nonce-{target_channel}-{reference_channel}-{reference_message}-{}",
                content.chars().count()
            ))
        }
    }

    struct EditErrorClient {
        status: reqwest::StatusCode,
        discord_code: Option<i64>,
    }

    impl DiscordOutboundClient for EditErrorClient {
        async fn post_message(
            &self,
            _target_channel: &str,
            _content: &str,
        ) -> Result<String, DispatchMessagePostError> {
            unreachable!("edit classification test never posts")
        }

        async fn edit_message(
            &self,
            _target_channel: &str,
            _message_id: &str,
            _content: &str,
        ) -> Result<String, DispatchMessagePostError> {
            Err(DispatchMessagePostError::http(
                DispatchMessagePostErrorKind::Other,
                self.status,
                self.discord_code,
                "mock Discord edit failure".to_string(),
            ))
        }
    }

    async fn classified_edit_result(
        status: reqwest::StatusCode,
        discord_code: Option<i64>,
    ) -> DeliveryResult {
        let message = DiscordOutboundMessage::new(
            "task-card-edit",
            "task-card-edit:no-dedup",
            "updated card",
            ChannelId::new(123),
            DiscordOutboundPolicy::preserve_inline_content().without_idempotency(),
        )
        .with_operation(OutboundOperation::Edit {
            message_id: MessageId::new(456),
        });
        deliver_outbound(
            &EditErrorClient {
                status,
                discord_code,
            },
            &OutboundDeduper::new(),
            message,
        )
        .await
    }

    #[tokio::test]
    async fn task_notification_edit_replacement_requires_structured_discord_unknown_message() {
        assert!(matches!(
            classified_edit_result(reqwest::StatusCode::NOT_FOUND, Some(10_008)).await,
            DeliveryResult::ConfirmedMissing { .. }
        ));
        assert!(matches!(
            classified_edit_result(reqwest::StatusCode::NOT_FOUND, Some(50_001)).await,
            DeliveryResult::PermanentFailure { .. }
        ));
        assert!(matches!(
            classified_edit_result(reqwest::StatusCode::INTERNAL_SERVER_ERROR, Some(10_008)).await,
            DeliveryResult::TransientFailure { .. }
        ));
    }

    #[tokio::test]
    async fn dispatch_v3_envelope_retries_minimal_fallback_after_length_error() {
        let client = MockClient::default();
        client.fail_next_with_length();
        let dedup = OutboundDeduper::new();
        let message = DiscordOutboundMessage::new(
            "dispatch:1436",
            "dispatch:1436:notify",
            "A".repeat(180),
            ChannelId::new(123),
            DiscordOutboundPolicy::review_notification(),
        )
        .with_summary("minimal fallback message");

        let result = deliver_outbound(&client, &dedup, message).await;

        match result {
            DeliveryResult::Fallback { fallback_used, .. } => {
                assert_eq!(fallback_used, FallbackUsed::MinimalFallback);
            }
            other => panic!("expected minimal fallback, got {other:?}"),
        }
        assert_eq!(
            client.posts(),
            vec![
                ("123".to_string(), "A".repeat(180)),
                ("123".to_string(), "minimal fallback message".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn truncate_with_marker_respects_limit_with_multibyte_content() {
        let client = MockClient::default();
        let message = DiscordOutboundMessage::new(
            "dispatch:multibyte",
            "dispatch:multibyte:notify",
            format!("가{}끝", "🙂".repeat(1_000)),
            ChannelId::new(123),
            DiscordOutboundPolicy::review_notification(),
        );

        let result = deliver_outbound(&client, &OutboundDeduper::new(), message).await;

        assert!(matches!(
            result,
            DeliveryResult::Fallback {
                fallback_used: FallbackUsed::LengthCompacted,
                ..
            }
        ));
        let posts = client.posts();
        assert_eq!(posts.len(), 1);
        let (_, content) = &posts[0];
        assert!(content.starts_with("가🙂"));
        assert!(content.ends_with("[… truncated]"));
        assert_eq!(content.encode_utf16().count(), 1_900);
        assert!(!content.contains('\u{FFFD}'));
    }

    #[tokio::test]
    async fn compact_delivery_keeps_body_after_short_heading_and_prefers_late_newline() {
        for (heading, keep_body) in [
            ("경보🙂".to_owned(), true),
            ("가".repeat(650), true),
            ("가".repeat(950), false),
        ] {
            let client = MockClient::default();
            let body = format!("{heading}\n{}", "b".repeat(2000));
            let message = DiscordOutboundMessage::new(
                "review",
                "notify",
                body,
                ChannelId::new(123),
                DiscordOutboundPolicy::review_notification(),
            );
            let result = deliver_outbound(&client, &OutboundDeduper::new(), message).await;
            assert!(matches!(
                result,
                DeliveryResult::Fallback {
                    fallback_used: FallbackUsed::LengthCompacted,
                    ..
                }
            ));
            let posts = client.posts();
            assert_eq!(posts.len(), 1);
            let content = &posts[0].1;
            assert!(content.starts_with(&heading));
            assert!(content.ends_with("\n\n[… truncated]"));
            if keep_body {
                assert!(content.contains("\nbbbbb"));
                assert_eq!(discord_message_units(content), 1900);
            } else {
                assert_eq!(content, &format!("{heading}\n\n[… truncated]"));
            }
        }
    }

    #[tokio::test]
    async fn inline_preserves_hard_limit_and_refuses_instead_of_splitting() {
        let client = MockClient::default();
        let dedup = OutboundDeduper::new();
        let body = "🙂".repeat(1000);
        let make = |content: String| {
            DiscordOutboundMessage::new(
                "inline",
                "same-event",
                content,
                ChannelId::new(123),
                DiscordOutboundPolicy::preserve_inline_content(),
            )
        };
        let rejected = deliver_outbound(&client, &dedup, make(format!("{body}x"))).await;
        assert!(matches!(rejected, DeliveryResult::PermanentFailure { .. }));
        assert!(client.posts().is_empty());
        let accepted = deliver_outbound(&client, &dedup, make(body.clone())).await;
        assert!(matches!(accepted, DeliveryResult::Sent { .. }));
        assert_eq!(client.posts(), vec![("123".to_string(), body)]);
    }

    #[tokio::test]
    async fn v3_referenced_send_preserves_reference_and_dedupes() {
        let client = MockClient::default();
        let dedup = OutboundDeduper::new();
        let make = || {
            DiscordOutboundMessage::new(
                "intake-reaction-control:123:456",
                "intake-reaction-control:123:456:already_stopping",
                "Already stopping...",
                ChannelId::new(123),
                DiscordOutboundPolicy::preserve_inline_content(),
            )
            .with_reference(OutboundReferenceContext::reply_to(
                ChannelId::new(123),
                poise::serenity_prelude::MessageId::new(456),
            ))
            .with_create_nonce("stable-lifecycle-nonce")
        };

        let first = deliver_outbound(&client, &dedup, make()).await;
        assert!(matches!(first, DeliveryResult::Sent { .. }));
        let second = deliver_outbound(&client, &dedup, make()).await;

        match second {
            DeliveryResult::Duplicate {
                existing_messages, ..
            } => {
                assert_eq!(
                    existing_messages[0].raw_message_id,
                    "msg-ref-nonce-123-123-456-19"
                );
            }
            other => panic!("expected duplicate, got {other:?}"),
        }
        assert!(client.posts().is_empty());
        assert!(client.referenced_posts().is_empty());
        assert_eq!(
            client.referenced_nonce_posts(),
            vec![(
                "123".to_string(),
                "Already stopping...".to_string(),
                "123".to_string(),
                "456".to_string(),
                "stable-lifecycle-nonce".to_string(),
            )]
        );

        let after_restart = deliver_outbound(&client, &OutboundDeduper::new(), make()).await;
        assert!(matches!(after_restart, DeliveryResult::Sent { .. }));
        let attempts = client.referenced_nonce_posts();
        assert_eq!(
            attempts.len(),
            2,
            "a fresh process-local deduper retries transport"
        );
        assert_eq!(
            attempts[0].4, attempts[1].4,
            "restart retry must reuse the nonce"
        );
    }

    #[tokio::test]
    async fn shared_deduper_blocks_same_key_across_producers() {
        use crate::services::discord::outbound::shared_outbound_deduper;

        let client = MockClient::default();
        let suffix = uuid::Uuid::new_v4();
        let correlation_id = format!("cross-producer:{suffix}");
        let semantic_event_id = format!("cross-producer:{suffix}:notify");
        let producer_a = || {
            DiscordOutboundMessage::new(
                correlation_id.clone(),
                semantic_event_id.clone(),
                "from producer A",
                ChannelId::new(123),
                DiscordOutboundPolicy::review_notification(),
            )
        };
        let producer_b = || {
            DiscordOutboundMessage::new(
                correlation_id.clone(),
                semantic_event_id.clone(),
                "from producer B",
                ChannelId::new(123),
                DiscordOutboundPolicy::review_notification(),
            )
        };

        let first = deliver_outbound(&client, shared_outbound_deduper(), producer_a()).await;
        let second = deliver_outbound(&client, shared_outbound_deduper(), producer_b()).await;

        assert!(matches!(first, DeliveryResult::Sent { .. }));
        match second {
            DeliveryResult::Duplicate {
                dedup_key,
                existing_messages,
            } => {
                assert_eq!(dedup_key.correlation_id, correlation_id);
                assert_eq!(dedup_key.semantic_event_id, semantic_event_id);
                assert_eq!(existing_messages[0].raw_message_id, "msg-123-15");
            }
            other => panic!("expected duplicate, got {other:?}"),
        }
        assert_eq!(
            client.posts(),
            vec![("123".to_string(), "from producer A".to_string())]
        );
    }

    #[tokio::test]
    async fn v3_dedup_reservation_suppresses_concurrent_retry_send() {
        for (case, concurrent, fail_first) in [
            ("2368", true, false),
            ("2368:owner-fail", true, true),
            ("2368:terminal-fail", false, true),
        ] {
            let client = MockClient::default();
            if concurrent {
                client.set_post_delay_ms(50);
            }
            if fail_first {
                client.fail_next_send();
            }
            let dedup = OutboundDeduper::new();
            let send = || {
                deliver_outbound(
                    &client,
                    &dedup,
                    DiscordOutboundMessage::new(
                        format!("dispatch:{case}"),
                        "dispatch:2368:notify",
                        "hello",
                        ChannelId::new(123),
                        DiscordOutboundPolicy::review_notification(),
                    ),
                )
            };
            let (first, second) = if concurrent {
                tokio::join!(send(), send())
            } else {
                (send().await, send().await)
            };
            let results = [&first, &second];
            assert_eq!(
                results
                    .iter()
                    .filter(|result| matches!(result, DeliveryResult::Sent { .. }))
                    .count(),
                1,
                "{case}"
            );
            if fail_first {
                assert_eq!(
                    results
                        .iter()
                        .filter(|result| matches!(result, DeliveryResult::TransientFailure { .. }))
                        .count(),
                    1,
                    "{case}"
                );
            } else {
                assert_eq!(
                    results
                        .iter()
                        .filter(|result| matches!(result, DeliveryResult::Duplicate { .. }))
                        .count(),
                    1,
                    "{case}"
                );
            }
            if !concurrent {
                assert!(matches!(first, DeliveryResult::TransientFailure { .. }));
                assert!(matches!(second, DeliveryResult::Sent { .. }));
            }
            assert_eq!(client.posts().len(), 1 + usize::from(fail_first), "{case}");
        }
    }
}

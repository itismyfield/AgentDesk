use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::delivery::{deliver_outbound, first_raw_message_id};
use super::message::{DiscordOutboundMessage, OutboundReferenceContext};
use super::policy::DiscordOutboundPolicy;
use super::shared_outbound_deduper;
use super::transport::outbound_fingerprint;
use crate::domain::outbound::result::DeliveryResult;
use crate::services::discord::SharedData;
use crate::services::discord::gateway::{SerenityOutboundClient, parse_message_id};

pub mod recovery_notice;

pub async fn send_referenced_lifecycle_notice(
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    reference_message_id: MessageId,
    content: &str,
    correlation_id: String,
    semantic_event_id: String,
) -> Result<Option<MessageId>, String> {
    let client = SerenityOutboundClient { http, shared };
    let nonce = referenced_lifecycle_notice_nonce(
        channel_id,
        reference_message_id,
        &correlation_id,
        &semantic_event_id,
    );
    let msg = DiscordOutboundMessage::new(
        correlation_id,
        semantic_event_id,
        content,
        channel_id,
        DiscordOutboundPolicy::preserve_inline_content(),
    )
    .with_reference(OutboundReferenceContext::reply_to(
        channel_id,
        reference_message_id,
    ))
    .with_create_nonce(nonce);
    delivery_message_id(deliver_outbound(&client, shared_outbound_deduper(), msg).await)
}

/// A lifecycle notice for an input with no Discord message to reply to, under the same fixed
/// nonce rule: a repeat of one request returns the message the first one made.
pub(in crate::services::discord) async fn send_unreferenced_lifecycle_notice(
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    content: &str,
    correlation_id: String,
    semantic_event_id: String,
) -> Result<Option<MessageId>, String> {
    let client = SerenityOutboundClient { http, shared };
    let nonce = outbound_fingerprint(&[
        "unreferenced-lifecycle-notice",
        &channel_id.get().to_string(),
        &correlation_id,
        &semantic_event_id,
    ]);
    let msg = DiscordOutboundMessage::new(
        correlation_id,
        semantic_event_id,
        content,
        channel_id,
        DiscordOutboundPolicy::preserve_inline_content(),
    )
    .with_create_nonce(nonce);
    delivery_message_id(deliver_outbound(&client, shared_outbound_deduper(), msg).await)
}

fn referenced_lifecycle_notice_nonce(
    channel_id: ChannelId,
    reference_message_id: MessageId,
    correlation_id: &str,
    semantic_event_id: &str,
) -> String {
    outbound_fingerprint(&[
        "referenced-lifecycle-notice",
        &channel_id.get().to_string(),
        &reference_message_id.get().to_string(),
        correlation_id,
        semantic_event_id,
    ])
}

fn delivery_message_id(result: DeliveryResult) -> Result<Option<MessageId>, String> {
    let messages = match result {
        DeliveryResult::Sent { messages, .. }
        | DeliveryResult::Fallback { messages, .. }
        | DeliveryResult::Duplicate {
            existing_messages: messages,
            ..
        } => messages,
        DeliveryResult::Skip { .. } => return Ok(None),
        DeliveryResult::TransientFailure { reason }
        | DeliveryResult::PermanentFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason } => return Err(reason),
    };
    first_raw_message_id(&messages)
        .as_deref()
        .map(parse_message_id)
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::super::DiscordOutboundClient;
    use super::referenced_lifecycle_notice_nonce;
    use poise::serenity_prelude::{ChannelId, MessageId};

    #[tokio::test]
    async fn invalid_zero_destination_or_reference_fails_before_http() {
        use super::*;
        use crate::services::discord::outbound::raw_output::tests as fixture;
        let mock = fixture::Mock::start(vec![fixture::reply(
            "401 Unauthorized",
            &[],
            r#"{"message":"401: Unauthorized","code":0}"#,
        )])
        .await;
        let client = SerenityOutboundClient {
            http: Arc::new(fixture::client(&mock)),
            shared: crate::services::discord::make_shared_data_for_tests_with_storage(None),
        };
        assert!(client.post_message("0", "body").await.is_err());
        assert!(client.edit_message("7", "0", "body").await.is_err());
        assert!(mock.requests().is_empty());
        assert!(
            client
                .post_message_with_reference("0", "body", "7", "42")
                .await
                .is_err()
        );
        assert!(mock.requests().is_empty());
        assert!(
            client
                .post_message_with_reference_and_nonce("0", "body", "7", "42", "nonce")
                .await
                .is_err()
        );
        assert!(mock.requests().is_empty());
        for (channel, message) in [("0", "42"), ("7", "0"), ("7", "opaque/α")] {
            assert!(
                client
                    .post_message_with_reference("7", "body", channel, message)
                    .await
                    .is_err()
            );
            assert!(mock.requests().is_empty());
            assert!(
                client
                    .post_message_with_reference_and_nonce("7", "body", channel, message, "nonce")
                    .await
                    .is_err()
            );
            assert!(mock.requests().is_empty());
        }
    }

    #[tokio::test]
    async fn common_reference_posts_are_observed_once() {
        use super::*;
        use crate::services::discord::outbound::raw_output::tests as fixture;
        if fixture::isolated(
            concat!(module_path!(), "::common_reference_posts_are_observed_once")
                .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
        ) {
            return;
        }
        let mock = fixture::Mock::start(vec![
            fixture::message(9001),
            fixture::message(9002),
            fixture::message(9003),
            fixture::message(9004),
        ])
        .await;
        let client = SerenityOutboundClient {
            http: Arc::new(fixture::client(&mock)),
            shared: crate::services::discord::make_shared_data_for_tests_with_storage(None),
        };
        async {
            client
                .post_message(&fixture::CHANNEL.to_string(), "body")
                .await
                .unwrap();
            client
                .post_message_with_reference(
                    &fixture::CHANNEL.to_string(),
                    "body",
                    &fixture::CHANNEL.to_string(),
                    "8001",
                )
                .await
                .unwrap();
            client
                .post_message_with_nonce(&fixture::CHANNEL.to_string(), "body", "plain-nonce")
                .await
                .unwrap();
            client
                .post_message_with_reference_and_nonce(
                    &fixture::CHANNEL.to_string(),
                    "body",
                    &fixture::CHANNEL.to_string(),
                    "8001",
                    "nonce",
                )
                .await
                .unwrap();
        }
        .await;
        let requests = mock.requests();
        assert_eq!(requests.len(), 4);
        let reply: serde_json::Value = serde_json::from_slice(&requests[1].1).unwrap();
        assert_eq!(reply["message_reference"]["message_id"], "8001");
        assert_eq!(reply["message_reference"]["fail_if_not_exists"], false);
        assert!(reply["nonce"].is_null());
        let plain: serde_json::Value = serde_json::from_slice(&requests[2].1).unwrap();
        assert_eq!(plain["nonce"], "plain-nonce");
        assert_eq!(plain["enforce_nonce"], true);
        let payload: serde_json::Value = serde_json::from_slice(&requests[3].1).unwrap();
        assert_eq!(payload["nonce"], "nonce");
        assert_eq!(payload["enforce_nonce"], true);
        assert_eq!(payload["message_reference"]["message_id"], "8001");
        assert_eq!(payload["message_reference"]["fail_if_not_exists"], false);
    }

    #[test]
    fn lifecycle_notice_nonce_is_stable_and_semantic_event_scoped() {
        let channel_id = ChannelId::new(123);
        let message_id = MessageId::new(456);
        let first = referenced_lifecycle_notice_nonce(
            channel_id,
            message_id,
            "intake-reaction-control:123:456",
            "intake-reaction-control:123:456:queue_reaction_failed",
        );
        let retry = referenced_lifecycle_notice_nonce(
            channel_id,
            message_id,
            "intake-reaction-control:123:456",
            "intake-reaction-control:123:456:queue_reaction_failed",
        );
        let distinct_reason = referenced_lifecycle_notice_nonce(
            channel_id,
            message_id,
            "intake-reaction-control:123:456",
            "intake-reaction-control:123:456:queued_card_post_failed",
        );

        assert_eq!(
            first, retry,
            "retries across process-local dedupers need one nonce"
        );
        assert_ne!(
            first, distinct_reason,
            "different lifecycle reasons must not coalesce"
        );
        assert_eq!(first.len(), 16);
    }
}

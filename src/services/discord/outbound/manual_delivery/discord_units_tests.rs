use std::sync::{Arc, Mutex};

use super::{
    DiscordOutboundClient, DispatchMessagePostError, ManualDeliveryOutcome, OutboundDeduper,
    UtilityBotRole, deliver_manual_notification,
};
use crate::domain::outbound::port::DispatchMessagePostErrorKind;
use crate::services::discord::formatting::discord_message_units;

pub(super) async fn send_resolved_manual_message<C: DiscordOutboundClient>(
    client: &C,
    dedup: &OutboundDeduper,
    request: super::ResolvedManualMessage<'_>,
) -> (&'static str, String) {
    let options = super::super::send_gate::ManualOutboundOptions {
        trusted_internal_outbox: request.notification.routine_nonce_enabled,
        ..Default::default()
    };
    super::send_authorized_manual_message(client, dedup, request, &options)
        .await
        .reply()
}

#[derive(Clone, Default)]
pub(super) struct MockManualOutboundClient {
    pub(super) stall_and_fail_second: bool,
    pub(super) posts: Arc<Mutex<Vec<String>>>,
    pub(super) post_targets: Arc<Mutex<Vec<String>>>,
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

    async fn post_text_attachment(
        &self,
        _target_channel: &str,
        _content: &str,
        _summary: Option<&str>,
        _: Option<&str>,
    ) -> Result<String, DispatchMessagePostError> {
        Ok("attachment-message-1".to_string())
    }
}

const CHANNEL: &str = "5998091";
const ANNOUNCE: &str = "announce";

async fn send(
    client: &MockManualOutboundClient,
    content: &str,
    bot: &str,
) -> ManualDeliveryOutcome {
    let dedup = OutboundDeduper::new();
    deliver_manual_notification(
        client,
        &dedup,
        super::ManualNotification {
            channel_id: CHANNEL,
            content,
            bot,
            source: "test",
            summary: None,
            delivery_id: None,
            routine_nonce_enabled: false,
        },
    )
    .await
}

fn attachment_outcome() -> ManualDeliveryOutcome {
    ManualDeliveryOutcome::Sent {
        message_id: "attachment-message-1".to_string(),
        delivery: Some("summary+txt"),
    }
}

fn single_send_outcome() -> ManualDeliveryOutcome {
    ManualDeliveryOutcome::Sent {
        message_id: "message-1".to_string(),
        delivery: None,
    }
}

fn assert_chunked(client: &MockManualOutboundClient, outcome: ManualDeliveryOutcome, body: &str) {
    let posts = client.posts.lock().unwrap().clone();
    assert!(posts.len() >= 2, "expected chunked posts, got {posts:?}");
    assert!(
        posts
            .iter()
            .all(|chunk| discord_message_units(chunk) <= 2000)
    );
    assert_eq!(posts.concat(), body);
    assert_eq!(
        outcome,
        ManualDeliveryOutcome::Sent {
            message_id: format!("message-{}", posts.len()),
            delivery: Some("chunked"),
        }
    );
}

fn supplementary_over_limit() -> String {
    let body = "😀".repeat(1001);
    assert_eq!(body.chars().count(), 1001);
    assert_eq!(discord_message_units(&body), 2002);
    body
}

#[tokio::test]
async fn send_routes_supplementary_body_over_2000_units_to_attachment_or_chunks() {
    let body = supplementary_over_limit();
    for bot in [ANNOUNCE, UtilityBotRole::Notify.alias()] {
        let client = MockManualOutboundClient::default();
        let outcome = send(&client, &body, bot).await;
        if bot == ANNOUNCE {
            assert_eq!(outcome, attachment_outcome());
            assert!(client.posts.lock().unwrap().is_empty());
        } else {
            assert_chunked(&client, outcome, &body);
            assert!(
                client
                    .post_targets
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|t| t == CHANNEL)
            );
        }
    }
}

#[tokio::test]
async fn supplementary_body_at_2000_units_is_one_unmodified_post() {
    let body = "😀".repeat(1000);
    assert_eq!(discord_message_units(&body), 2000);

    let client = MockManualOutboundClient::default();
    assert_eq!(send(&client, &body, ANNOUNCE).await, single_send_outcome());
    assert_eq!(*client.posts.lock().unwrap(), vec![body]);
}

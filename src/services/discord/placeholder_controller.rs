use poise::serenity_prelude::{ChannelId, Http, MessageId};
use std::sync::Arc;
use std::time::Duration;

use super::SharedData;
use super::gateway::gateway_outbound_message;
use super::outbound::delivery::{deliver_outbound, delivery_raw_message_id};
use super::outbound::message::OutboundOperation;
use super::outbound::{
    DeliveryResult, DiscordOutboundClient, SerenityOutboundClient, shared_outbound_deduper,
};
use super::synthetic_headless_message_id::is_synthetic_headless_message_id_raw;

const EDIT_RETRY_MAX_ATTEMPTS: u32 = 3;
const EDIT_RETRY_BASE_DELAY: Duration = Duration::from_millis(500);

pub async fn edit_message_with_retry(
    http: Arc<Http>,
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    message_id: MessageId,
    content: &str,
) -> Result<(), String> {
    let client = SerenityOutboundClient::new(http, shared);
    edit_with_retry(&client, channel_id, message_id, content).await
}

async fn edit_with_retry<C: DiscordOutboundClient>(
    client: &C,
    channel_id: ChannelId,
    message_id: MessageId,
    content: &str,
) -> Result<(), String> {
    if is_synthetic_headless_message_id_raw(message_id.get()) {
        return Err("synthetic id has no Discord message".to_string());
    }
    let mut retries = 0;
    loop {
        let message = gateway_outbound_message(channel_id, content)
            .with_operation(OutboundOperation::Edit { message_id });
        let result = deliver_outbound(client, shared_outbound_deduper(), message).await;
        if !matches!(result, DeliveryResult::TransientFailure { .. })
            || retries + 1 == EDIT_RETRY_MAX_ATTEMPTS
        {
            return delivery_raw_message_id(result).map(|_| ());
        }
        tokio::time::sleep(EDIT_RETRY_BASE_DELAY * 2u32.pow(retries)).await;
        retries += 1;
    }
}

#[cfg(test)]
mod edit_retry_tests {
    use super::*;
    use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};
    use reqwest::StatusCode;
    use std::sync::Mutex;

    struct ScriptedClient {
        failures: Mutex<Vec<Option<StatusCode>>>,
        calls: Mutex<u32>,
    }

    impl ScriptedClient {
        fn failing(failures: &[Option<StatusCode>]) -> Self {
            Self {
                failures: Mutex::new(failures.to_vec()),
                calls: Mutex::new(0),
            }
        }

        async fn edit(&self, message_id: u64) -> Result<(), String> {
            edit_with_retry(self, ChannelId::new(1), MessageId::new(message_id), "x").await
        }

        fn calls(&self) -> u32 {
            *self.calls.lock().unwrap()
        }
    }

    impl DiscordOutboundClient for ScriptedClient {
        async fn post_message(
            &self,
            _target_channel: &str,
            _content: &str,
        ) -> Result<String, DispatchMessagePostError> {
            panic!("an edit must not post a new message")
        }

        async fn edit_message(
            &self,
            _target_channel: &str,
            message_id: &str,
            _content: &str,
        ) -> Result<String, DispatchMessagePostError> {
            *self.calls.lock().unwrap() += 1;
            let mut failures = self.failures.lock().unwrap();
            if failures.is_empty() {
                return Ok(message_id.to_string());
            }
            let kind = DispatchMessagePostErrorKind::Other;
            Err(match failures.remove(0) {
                Some(StatusCode::NOT_FOUND) => DispatchMessagePostError::http(
                    kind,
                    StatusCode::NOT_FOUND,
                    Some(10_008),
                    "Unknown Message".to_string(),
                ),
                Some(status) => {
                    DispatchMessagePostError::http(kind, status, None, status.to_string())
                }
                None => DispatchMessagePostError::new(kind, "transport failure".to_string()),
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_synthetic_id_is_never_edited() {
        let client = ScriptedClient::failing(&[]);
        assert!(client.edit(u64::MAX).await.is_err());
        assert_eq!(client.calls(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_recovers_from_rate_limit_then_succeeds() {
        let client = ScriptedClient::failing(&[Some(StatusCode::TOO_MANY_REQUESTS)]);
        assert!(client.edit(2).await.is_ok());
        assert_eq!(client.calls(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_surfaces_permanent_errors_without_extra_attempts() {
        for status in [StatusCode::NOT_FOUND, StatusCode::FORBIDDEN] {
            let client = ScriptedClient::failing(&[Some(status)]);
            assert!(client.edit(2).await.is_err());
            assert_eq!(client.calls(), 1, "{status}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retry_exhausts_budget_on_persistent_transient_errors() {
        let started = tokio::time::Instant::now();
        let client = ScriptedClient::failing(&[None, Some(StatusCode::BAD_GATEWAY), None]);
        assert!(client.edit(2).await.is_err());
        assert_eq!(client.calls(), 3);
        assert_eq!(started.elapsed(), Duration::from_millis(1_500));
    }
}

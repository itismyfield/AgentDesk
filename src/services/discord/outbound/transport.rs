//! Shared Discord outbound transport and in-process dedup primitives.
//!
//! The transport port lives in `domain::outbound::port`; this adapter keeps the
//! HTTP/Serenity implementations and the in-memory dedup authority.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_runtime::services::discord_http::{Edit, HttpOutbound};
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use crate::domain::conversation::ConversationId;
use crate::domain::outbound::intent::OutboundIntent;
use crate::domain::outbound::port::{
    DiscordOutboundClient, DispatchMessagePostError, DispatchMessagePostErrorKind, OutboundDelivery,
};
use crate::domain::outbound::result::DeliveryResult;
use crate::services::discord::SharedData;
use crate::services::discord::id_bridge::discord_channel_from_conversation;

pub(in crate::services::discord) fn parse_channel_id(
    raw: &str,
) -> Result<ChannelId, DispatchMessagePostError> {
    let key = raw.parse::<u64>().map_err(|error| {
        DispatchMessagePostError::new(
            DispatchMessagePostErrorKind::Other,
            format!("invalid Discord channel id {raw}: {error}"),
        )
    })?;
    discord_channel_from_conversation(ConversationId::new(key)).map_err(|error| {
        DispatchMessagePostError::new(DispatchMessagePostErrorKind::Other, error.to_string())
    })
}

pub async fn post_serenity_message_with_nonce(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    content: &str,
    reference: Option<(ChannelId, MessageId)>,
    nonce: &str,
    enforce_nonce: bool,
) -> Result<String, serenity::Error> {
    let mut message = serenity::CreateMessage::new()
        .content(content)
        .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
        .enforce_nonce(enforce_nonce)
        .allowed_mentions(crate::services::message_outbox::mentions::relay_allowed_mentions());
    if let Some((reference_channel, reference_message)) = reference {
        message = message.reference_message(
            serenity::MessageReference::from((reference_channel, reference_message))
                .fail_if_not_exists(false),
        );
    }
    crate::services::discord::rate_limit_wait(shared, channel_id).await;
    super::raw_output::request(
        channel_id,
        super::raw_output::Operation::Post,
        channel_id.send_message(http, message),
    )
    .await
    .map(|message| message.id.get().to_string())
}

/// Short stable fingerprint for outbound idempotency keys. Parts are separated
/// before hashing so concatenated inputs cannot collide by boundary changes.
pub fn outbound_fingerprint(parts: &[&str]) -> String {
    outbound_full_fingerprint(parts).chars().take(16).collect()
}

pub(in crate::services::discord) fn outbound_full_fingerprint(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

/// In-memory dedup table keyed on the serialized v3 outbound dedup key.
///
/// Follow-up slices can swap this for a durable table without touching
/// callers.
#[derive(Clone, Default)]
pub struct OutboundDeduper {
    inner: Arc<Mutex<HashMap<String, OutboundDedupState>>>,
}

impl OutboundDeduper {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns the previously-delivered payload, if any.
    pub(crate) fn lookup(&self, key: &str) -> Option<String> {
        let guard = self.inner.lock().ok()?;
        match guard.get(key) {
            Some(OutboundDedupState::Delivered(message_id)) => Some(message_id.clone()),
            Some(OutboundDedupState::InFlight { .. }) | None => None,
        }
    }

    pub(crate) fn record(&self, key: &str, message_id: &str) {
        let notify = if let Ok(mut guard) = self.inner.lock() {
            let notify = match guard.get(key) {
                Some(OutboundDedupState::InFlight { notify }) => Some(notify.clone()),
                _ => None,
            };
            guard.insert(
                key.to_string(),
                OutboundDedupState::Delivered(message_id.to_string()),
            );
            notify
        } else {
            None
        };
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
    }

    /// Atomically claims `key` for a send attempt.
    pub(crate) fn reserve(&self, key: &str) -> OutboundDedupClaim {
        if let Ok(mut guard) = self.inner.lock() {
            match guard.get(key) {
                Some(OutboundDedupState::Delivered(message_id)) => {
                    return OutboundDedupClaim::Duplicate(message_id.clone());
                }
                Some(OutboundDedupState::InFlight { notify }) => {
                    return OutboundDedupClaim::InFlight(OutboundDedupInFlight {
                        key: key.to_string(),
                        dedup: self.clone(),
                        notify: notify.clone(),
                    });
                }
                None => {
                    let notify = Arc::new(Notify::new());
                    guard.insert(key.to_string(), OutboundDedupState::InFlight { notify });
                    return OutboundDedupClaim::Reserved(OutboundDedupReservation {
                        key: key.to_string(),
                        dedup: self.clone(),
                        completed: false,
                    });
                }
            }
        }
        OutboundDedupClaim::InFlight(OutboundDedupInFlight {
            key: key.to_string(),
            dedup: self.clone(),
            notify: Arc::new(Notify::new()),
        })
    }

    fn release_inflight(&self, key: &str) {
        let notify = if let Ok(mut guard) = self.inner.lock() {
            match guard.get(key) {
                Some(OutboundDedupState::InFlight { notify }) => {
                    let notify = notify.clone();
                    guard.remove(key);
                    Some(notify)
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
    }

    fn inflight_matches(&self, key: &str, expected: &Arc<Notify>) -> Option<bool> {
        let guard = self.inner.lock().ok()?;
        Some(matches!(
            guard.get(key),
            Some(OutboundDedupState::InFlight { notify }) if Arc::ptr_eq(notify, expected)
        ))
    }
}

#[derive(Clone)]
enum OutboundDedupState {
    InFlight { notify: Arc<Notify> },
    Delivered(String),
}

pub enum OutboundDedupClaim {
    Reserved(OutboundDedupReservation),
    Duplicate(String),
    InFlight(OutboundDedupInFlight),
}

pub enum OutboundDedupWait {
    Delivered(String),
    Released,
    TimedOut,
}

pub struct OutboundDedupReservation {
    key: String,
    dedup: OutboundDeduper,
    completed: bool,
}

impl OutboundDedupReservation {
    pub(crate) fn record(&mut self, message_id: &str) {
        self.dedup.record(&self.key, message_id);
        self.completed = true;
    }

    pub(crate) fn release(&mut self) {
        if !self.completed {
            self.dedup.release_inflight(&self.key);
            self.completed = true;
        }
    }
}

impl Drop for OutboundDedupReservation {
    fn drop(&mut self) {
        self.release();
    }
}

pub struct OutboundDedupInFlight {
    key: String,
    dedup: OutboundDeduper,
    notify: Arc<Notify>,
}

impl OutboundDedupInFlight {
    pub(crate) async fn wait_for_delivery(self, timeout: Duration) -> OutboundDedupWait {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(message_id) = self.dedup.lookup(&self.key) {
                return OutboundDedupWait::Delivered(message_id);
            }
            match self.dedup.inflight_matches(&self.key, &self.notify) {
                Some(true) => {}
                Some(false) => return OutboundDedupWait::Released,
                None => return OutboundDedupWait::TimedOut,
            }
            let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now())
            else {
                return self
                    .dedup
                    .lookup(&self.key)
                    .map(OutboundDedupWait::Delivered)
                    .unwrap_or(OutboundDedupWait::TimedOut);
            };
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return self
                    .dedup
                    .lookup(&self.key)
                    .map(OutboundDedupWait::Delivered)
                    .unwrap_or(OutboundDedupWait::TimedOut);
            }
        }
    }
}

/// Reqwest-backed [`DiscordOutboundClient`] used by production call sites.
#[derive(Clone)]
pub struct HttpOutboundClient {
    client: reqwest::Client,
    token: String,
    discord_api_base: String,
}

impl HttpOutboundClient {
    pub(crate) fn new(
        client: reqwest::Client,
        token: impl Into<String>,
        discord_api_base: impl Into<String>,
    ) -> Self {
        Self {
            client,
            token: token.into(),
            discord_api_base: discord_api_base.into(),
        }
    }
}

/// Binds the process-wide deduper so callers cannot pick their own dedup store.
impl OutboundDelivery for HttpOutboundClient {
    fn deliver(
        &self,
        intent: OutboundIntent,
    ) -> impl std::future::Future<Output = DeliveryResult> + Send {
        super::delivery::deliver_outbound(
            self,
            super::shared_outbound_deduper(),
            intent.into(),
            None,
        )
    }
}

/// Engine producers reach this client and the process-wide deduper through this port.
pub(super) fn engine_http_deliver(
    conn: HttpOutbound,
    intent: OutboundIntent,
    summary: Option<String>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = DeliveryResult> + Send>> {
    Box::pin(async move {
        let client = HttpOutboundClient::new(conn.client, conn.token, conn.discord_api_base);
        let mut message = super::message::DiscordOutboundMessage::from(intent);
        if let Some(summary) = summary {
            message = message.with_summary(summary);
        }
        super::delivery::deliver_outbound(&client, super::shared_outbound_deduper(), message, None)
            .await
    })
}

pub(super) const ENGINE_HTTP_EDIT: Edit = |conn, channel_id, message_id, content| {
    Box::pin(async move {
        HttpOutboundClient::new(conn.client, conn.token, conn.discord_api_base)
            .edit_message(channel_id, message_id, content)
            .await
    })
};

impl DiscordOutboundClient for HttpOutboundClient {
    async fn post_message(
        &self,
        target_channel: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        super::raw_output::request_for_channel(
            target_channel,
            super::raw_output::Operation::Post,
            adk_runtime::services::discord_http::raw_message::post_raw_message_once(
                &self.client,
                &self.token,
                &self.discord_api_base,
                target_channel,
                content,
            ),
        )
        .await
        .inspect(|id| {
            if let (Ok(channel), Ok(message)) = (
                target_channel.parse::<std::num::NonZeroU64>(),
                id.parse::<std::num::NonZeroU64>(),
            ) {
                super::body_census::note_legacy_created(channel.get(), message.get());
            }
        })
    }

    async fn edit_message(
        &self,
        target_channel: &str,
        message_id: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        super::raw_output::request_for_channel(
            target_channel,
            super::raw_output::Operation::Edit,
            adk_runtime::services::discord_http::raw_message::edit_raw_message_once(
                &self.client,
                &self.token,
                &self.discord_api_base,
                target_channel,
                message_id,
                content,
            ),
        )
        .await
    }

    async fn resolve_dm_channel(&self, user_id: &str) -> Result<String, DispatchMessagePostError> {
        let url = adk_runtime::services::discord_http::discord_api_url(
            &self.discord_api_base,
            "/users/@me/channels",
        );
        let response = self
            .client
            .post(url)
            .header("Authorization", format!("Bot {}", self.token))
            .json(&serde_json::json!({ "recipient_id": user_id }))
            .send()
            .await
            .map_err(|error| {
                DispatchMessagePostError::new(
                    DispatchMessagePostErrorKind::Other,
                    format!("failed to resolve DM channel for user {user_id}: {error}"),
                )
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(DispatchMessagePostError::new(
                DispatchMessagePostErrorKind::Other,
                format!("failed to resolve DM channel for user {user_id}: HTTP {status} {body}"),
            ));
        }

        let body = response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| {
                DispatchMessagePostError::new(
                    DispatchMessagePostErrorKind::Other,
                    format!("failed to parse DM channel response for user {user_id}: {error}"),
                )
            })?;
        body.get("id")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                DispatchMessagePostError::new(
                    DispatchMessagePostErrorKind::Other,
                    format!("DM channel response for user {user_id} omitted channel id"),
                )
            })
    }
}

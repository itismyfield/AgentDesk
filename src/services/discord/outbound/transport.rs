//! Shared Discord outbound transport and in-process dedup primitives.
//!
//! The transport port lives in `domain::outbound::port`; this adapter keeps the
//! HTTP/Serenity implementations and the in-memory dedup authority.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::services::discord::http::link_preview_flags;
use adk_runtime::services::discord_http::{Edit, HttpOutbound};
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use crate::domain::conversation::{ConversationId, MessageRef};
use crate::domain::outbound::intent::OutboundIntent;
use crate::domain::outbound::port::{
    DiscordOutboundClient, DispatchMessagePostError, DispatchMessagePostErrorKind,
};
use crate::domain::outbound::result::DeliveryResult;
use crate::services::discord::SharedData;
use crate::services::discord::http::classify_discord_post_error;
use crate::services::discord::id_bridge::{
    conversation_from_discord, discord_channel_from_conversation, discord_message_from_ref,
};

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

pub(in crate::services::discord) struct SerenityOutboundClient {
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
    agent_text: bool,
}

impl SerenityOutboundClient {
    pub(in crate::services::discord) fn new(
        http: Arc<serenity::Http>,
        shared: Arc<SharedData>,
        agent_text: bool,
    ) -> Self {
        Self {
            http,
            shared,
            agent_text,
        }
    }

    async fn post(
        &self,
        target_channel: &str,
        content: &str,
        reference: Option<(&str, &str)>,
        nonce: Option<&str>,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        let reference = reference
            .map(|(channel, message)| parse_reference(channel, message))
            .transpose()?;
        let mut message =
            crate::services::discord::http::text_message(self.agent_text.then_some(channel_id))
                .content(content)
                .allowed_mentions(
                    crate::services::message_outbox::mentions::relay_allowed_mentions(),
                );
        if let Some(nonce) = nonce {
            message = message
                .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
                .enforce_nonce(true);
        }
        if let Some((reference_channel, reference_message)) = reference {
            message = message.reference_message(
                serenity::MessageReference::from((reference_channel, reference_message))
                    .fail_if_not_exists(false),
            );
        }
        crate::services::discord::rate_limit_wait(&self.shared, channel_id).await;
        super::raw_output::request(channel_id, channel_id.send_message(&self.http, message))
            .await
            .map(|message| message.id.get().to_string())
            .map_err(classify_discord_post_error)
    }
}

impl DiscordOutboundClient for SerenityOutboundClient {
    async fn post_message(
        &self,
        target_channel: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        self.post(target_channel, content, None, None).await
    }

    async fn post_message_with_reference(
        &self,
        target_channel: &str,
        content: &str,
        reference_channel: &str,
        reference_message: &str,
    ) -> Result<String, DispatchMessagePostError> {
        self.post(
            target_channel,
            content,
            Some((reference_channel, reference_message)),
            None,
        )
        .await
    }

    async fn post_message_with_nonce(
        &self,
        target_channel: &str,
        content: &str,
        nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        self.post(target_channel, content, None, Some(nonce)).await
    }

    async fn post_message_with_reference_and_nonce(
        &self,
        target_channel: &str,
        content: &str,
        reference_channel: &str,
        reference_message: &str,
        nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        self.post(
            target_channel,
            content,
            Some((reference_channel, reference_message)),
            Some(nonce),
        )
        .await
    }

    async fn edit_message(
        &self,
        target_channel: &str,
        message_id: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        let message_id = parse_message_id(message_id).map_err(|error| {
            DispatchMessagePostError::new(DispatchMessagePostErrorKind::Other, error)
        })?;
        crate::services::discord::rate_limit_wait(&self.shared, channel_id).await;
        super::raw_output::request(
            channel_id,
            channel_id.edit_message(
                &self.http,
                message_id,
                serenity::EditMessage::new()
                    .flags(link_preview_flags(self.agent_text.then_some(channel_id)))
                    .content(content)
                    .allowed_mentions(
                        crate::services::message_outbox::mentions::relay_allowed_mentions(),
                    ),
            ),
        )
        .await
        .map(|message| message.id.get().to_string())
        .map_err(classify_discord_post_error)
    }
}

fn parse_reference(
    raw_channel: &str,
    raw_message: &str,
) -> Result<(ChannelId, MessageId), DispatchMessagePostError> {
    let reference = MessageRef {
        conversation: conversation_from_discord(parse_channel_id(raw_channel)?),
        raw: raw_message.to_owned(),
    };
    discord_message_from_ref(&reference).map_err(|error| {
        DispatchMessagePostError::new(DispatchMessagePostErrorKind::Other, error.to_string())
    })
}

pub(in crate::services::discord) fn parse_message_id(raw: &str) -> Result<MessageId, String> {
    raw.parse::<std::num::NonZeroU64>()
        .map(|id| MessageId::new(id.get()))
        .map_err(|error| format!("invalid Discord message id {raw}: {error}"))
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

    pub(crate) fn lookup(&self, key: &str) -> Option<String> {
        self.inner.lock().ok()?.get(key)?.delivered.clone()
    }

    pub(crate) fn record(&self, key: &str, message_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let row = guard.entry(key.to_owned()).or_default();
        row.delivered = Some(message_id.to_owned());
        if let Some(notify) = row.active.take() {
            notify.notify_waiters();
        }
    }

    pub(crate) fn reserve(&self, key: &str) -> OutboundDedupClaim {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.claim(key, guard.entry(key.to_owned()).or_default())
    }

    pub(super) fn reserve_plan(
        &self,
        key: &str,
        plan: Option<[u8; 32]>,
    ) -> Option<OutboundDedupClaim> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let row = guard
            .entry(key.to_owned())
            .or_insert_with(|| OutboundDedupState {
                plan,
                ..Default::default()
            });
        (row.plan == plan).then(|| self.claim(key, row))
    }

    fn claim(&self, key: &str, row: &mut OutboundDedupState) -> OutboundDedupClaim {
        if let Some(message_id) = &row.delivered {
            OutboundDedupClaim::Duplicate(message_id.clone())
        } else if let Some(notify) = &row.active {
            OutboundDedupClaim::InFlight(OutboundDedupInFlight {
                key: key.to_owned(),
                dedup: self.clone(),
                notify: notify.clone(),
            })
        } else {
            row.active = Some(Arc::new(Notify::new()));
            OutboundDedupClaim::Reserved(OutboundDedupReservation {
                key: key.to_owned(),
                dedup: self.clone(),
                completed: false,
                confirmed: row.confirmed,
            })
        }
    }

    fn release_inflight(&self, key: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(row) = guard.get_mut(key)
            && let Some(notify) = row.active.take()
        {
            if row.plan.is_none() {
                guard.remove(key);
            }
            notify.notify_waiters();
        }
    }

    fn inflight_matches(&self, key: &str, expected: &Arc<Notify>) -> Option<bool> {
        let guard = self.inner.lock().ok()?;
        Some(
            guard
                .get(key)
                .and_then(|row| row.active.as_ref())
                .is_some_and(|active| Arc::ptr_eq(active, expected)),
        )
    }
}

#[derive(Default)]
struct OutboundDedupState {
    active: Option<Arc<Notify>>,
    delivered: Option<String>,
    plan: Option<[u8; 32]>,
    confirmed: usize,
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
    pub(super) confirmed: usize,
}

impl OutboundDedupReservation {
    pub(super) fn confirm_chunk(&self) {
        let mut guard = self.dedup.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(row) = guard.get_mut(&self.key) {
            row.confirmed += 1;
        }
    }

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
    pub(in crate::services::discord) agent_channel: Option<ChannelId>,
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
            agent_channel: None,
        }
    }
}

/// Engine producers reach this client and the process-wide deduper through this port.
pub(super) fn engine_http_deliver(
    conn: HttpOutbound,
    intent: OutboundIntent,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = DeliveryResult> + Send>> {
    Box::pin(async move {
        let client = HttpOutboundClient::new(conn.client, conn.token, conn.discord_api_base);
        super::delivery::deliver_outbound(&client, super::shared_outbound_deduper(), intent.into())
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
            adk_runtime::services::discord_http::raw_message::post_raw_message_once(
                &self.client,
                &self.token,
                &self.discord_api_base,
                target_channel,
                content,
                link_preview_flags(self.agent_channel),
            ),
        )
        .await
    }

    async fn edit_message(
        &self,
        target_channel: &str,
        message_id: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        super::raw_output::request_for_channel(
            target_channel,
            adk_runtime::services::discord_http::raw_message::edit_raw_message_once(
                &self.client,
                &self.token,
                &self.discord_api_base,
                target_channel,
                message_id,
                content,
                link_preview_flags(self.agent_channel),
            ),
        )
        .await
    }
}

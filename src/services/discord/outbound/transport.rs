use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::services::discord::http::{
    delete_channel_message, dispatch_channel_edit, link_preview_flags, post_message,
};
use adk_runtime::services::discord_http::{Edit, HttpOutbound};
use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::intent::OutboundIntent;
use crate::domain::outbound::port::{
    DispatchMessagePostError, DispatchMessagePostErrorKind, OutboundDelivery,
};
use crate::domain::outbound::result::DeliveryResult;
use crate::services::discord::SharedData;
use crate::services::discord::http::classify_discord_post_error;
use crate::services::discord::id_bridge::{channel_from_raw, message_from_raw};
use crate::services::discord::reaction_lifecycle::{
    ReactionRequest, try_reaction_raw_on_channel_detailed,
};
use crate::services::message_outbox::OutboxAttachment;

fn unsupported(what: String) -> DispatchMessagePostError {
    DispatchMessagePostError::new(
        DispatchMessagePostErrorKind::Other,
        format!("outbound client does not support {what}"),
    )
    .with_unsent(true)
}

#[allow(async_fn_in_trait)]
pub trait DiscordOutboundClient: Send + Sync {
    async fn post_message(
        &self,
        target_channel: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError>;

    async fn post_message_with_reference(
        &self,
        target_channel: &str,
        content: &str,
        _reference_channel: &str,
        _reference_message: &str,
    ) -> Result<String, DispatchMessagePostError> {
        self.post_message(target_channel, content).await
    }

    async fn post_message_with_nonce(
        &self,
        target_channel: &str,
        content: &str,
        _nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        self.post_message(target_channel, content).await
    }

    async fn post_message_with_reference_and_nonce(
        &self,
        target_channel: &str,
        content: &str,
        reference_channel: &str,
        reference_message: &str,
        _nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        self.post_message_with_reference(
            target_channel,
            content,
            reference_channel,
            reference_message,
        )
        .await
    }

    async fn edit_message(
        &self,
        target_channel: &str,
        message_id: &str,
        _content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        Err(unsupported(format!(
            "edit for channel {target_channel} message {message_id}"
        )))
    }

    async fn delete_message(
        &self,
        target_channel: &str,
        message_id: &str,
    ) -> Result<String, DispatchMessagePostError> {
        Err(unsupported(format!(
            "delete for channel {target_channel} message {message_id}"
        )))
    }

    async fn react(
        &self,
        target_channel: &str,
        message_id: &str,
        _emoji: char,
        _add: bool,
    ) -> Result<String, DispatchMessagePostError> {
        Err(unsupported(format!(
            "reactions for channel {target_channel} message {message_id}"
        )))
    }

    async fn post_binary_attachment(
        &self,
        target_channel: &str,
        _content: &str,
        _attachment: OutboxAttachment<'_>,
        _nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        Err(unsupported(format!(
            "image attachments for channel {target_channel}"
        )))
    }

    async fn post_text_attachment(
        &self,
        target_channel: &str,
        _content: &str,
        _summary: Option<&str>,
        _nonce: Option<&str>,
    ) -> Result<String, DispatchMessagePostError> {
        Err(unsupported(format!(
            "text attachments for channel {target_channel}"
        )))
    }
}

pub(in crate::services::discord) fn parse_channel_id(
    raw: &str,
) -> Result<ChannelId, DispatchMessagePostError> {
    let key = raw.parse::<u64>().map_err(|error| {
        DispatchMessagePostError::new(
            DispatchMessagePostErrorKind::Other,
            format!("invalid Discord channel id {raw}: {error}"),
        )
    })?;
    channel_from_raw(key).map_err(|error| {
        DispatchMessagePostError::new(DispatchMessagePostErrorKind::Other, error.to_string())
    })
}

pub(in crate::services::discord) struct SerenityOutboundClient {
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
}

impl SerenityOutboundClient {
    pub(in crate::services::discord) fn new(
        http: Arc<serenity::Http>,
        shared: Arc<SharedData>,
    ) -> Self {
        Self { http, shared }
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
        let mut message = crate::services::discord::http::text_message(None)
            .content(content)
            .allowed_mentions(crate::services::message_outbox::mentions::relay_allowed_mentions());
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
        post_message(&self.http, channel_id, message)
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
        let edit = serenity::EditMessage::new()
            .suppress_embeds(true)
            .content(content)
            .allowed_mentions(crate::services::message_outbox::mentions::relay_allowed_mentions());
        dispatch_channel_edit(&self.http, channel_id, message_id, edit)
            .await
            .map(|message| message.id.get().to_string())
            .map_err(classify_discord_post_error)
    }

    async fn delete_message(
        &self,
        target_channel: &str,
        message_id: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let (channel, message) = parse_reference(target_channel, message_id)?;
        delete_channel_message(&self.http, channel, message)
            .await
            .map(|()| message.get().to_string())
            .map_err(classify_discord_post_error)
    }

    async fn react(
        &self,
        target_channel: &str,
        message_id: &str,
        emoji: char,
        add: bool,
    ) -> Result<String, DispatchMessagePostError> {
        let (channel, message) = parse_reference(target_channel, message_id)?;
        let request = ReactionRequest {
            emoji,
            add,
            source: "outbound",
            observe: false,
        };
        try_reaction_raw_on_channel_detailed(&self.http, channel, message, request)
            .await
            .map(|()| message.get().to_string())
            .map_err(|error| {
                let kind = DispatchMessagePostErrorKind::Other;
                let detail = error.to_string();
                let status = error.status().map(reqwest::StatusCode::from_u16);
                match status {
                    Some(Ok(status)) => DispatchMessagePostError::http(kind, status, None, detail),
                    _ => DispatchMessagePostError::new(kind, detail),
                }
            })
    }
}

impl OutboundDelivery for SerenityOutboundClient {
    fn deliver(&self, intent: OutboundIntent) -> BoxFuture<'_, DeliveryResult> {
        Box::pin(super::delivery::deliver_outbound(
            self,
            super::shared_outbound_deduper(),
            intent.into(),
        ))
    }
}

fn parse_reference(
    raw_channel: &str,
    raw_message: &str,
) -> Result<(ChannelId, MessageId), DispatchMessagePostError> {
    let channel = parse_channel_id(raw_channel)?;
    let message = message_from_raw(raw_message).map_err(|error| {
        DispatchMessagePostError::new(DispatchMessagePostErrorKind::Other, error.to_string())
    })?;
    Ok((channel, message))
}

pub(in crate::services::discord) fn parse_message_id(raw: &str) -> Result<MessageId, String> {
    raw.parse::<std::num::NonZeroU64>()
        .map(|id| MessageId::new(id.get()))
        .map_err(|error| format!("invalid Discord message id {raw}: {error}"))
}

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

    pub(super) async fn reserve(&self, key: &str, plan: Option<[u8; 32]>) -> OutboundDedupClaim {
        loop {
            let notified = {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let row = guard
                    .entry(key.to_owned())
                    .or_insert_with(|| OutboundDedupState {
                        plan,
                        ..Default::default()
                    });
                if row.plan != plan {
                    return OutboundDedupClaim::Conflict;
                }
                if let Some(id) = &row.delivered {
                    return OutboundDedupClaim::Duplicate(id.clone());
                }
                let Some(active) = &row.active else {
                    row.active = Some(Arc::new(Notify::new()));
                    return OutboundDedupClaim::Reserved(OutboundDedupReservation {
                        key: key.to_owned(),
                        dedup: self.clone(),
                        completed: false,
                        confirmed: row.confirmed,
                    });
                };
                active.clone().notified_owned()
            };
            if tokio::time::timeout(Duration::from_secs(5), notified)
                .await
                .is_err()
            {
                return self
                    .lookup(key)
                    .map(OutboundDedupClaim::Duplicate)
                    .unwrap_or(OutboundDedupClaim::TimedOut);
            }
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
    Conflict,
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

pub(super) fn engine_http_deliver(
    conn: HttpOutbound,
    intent: OutboundIntent,
) -> BoxFuture<'static, DeliveryResult> {
    Box::pin(async move {
        if intent.reference.is_some() || intent.nonce.is_some() {
            return DeliveryResult::PermanentFailure {
                reason: "token outbound cannot carry a reply target or nonce".into(),
                unsent: true,
            };
        }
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
        adk_runtime::services::discord_http::raw_message::post_raw_message_once(
            &self.client,
            &self.token,
            &self.discord_api_base,
            target_channel,
            content,
            link_preview_flags(self.agent_channel),
        )
        .await
    }

    async fn edit_message(
        &self,
        target_channel: &str,
        message_id: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        adk_runtime::services::discord_http::raw_message::edit_raw_message_once(
            &self.client,
            &self.token,
            &self.discord_api_base,
            target_channel,
            message_id,
            content,
            link_preview_flags(self.agent_channel),
        )
        .await
    }
}

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::delivery::{deliver_outbound, post_failure_result};
use super::message::DiscordOutboundMessage;
use super::raw_output::certainly_unsent;
use crate::services::discord::http::{
    delete_channel_message, dispatch_channel_edit, dispatch_channel_message, is_unknown_message,
    link_preview_flags, post_message,
};
use adk_runtime::services::discord_http::{Edit, HttpOutbound};
use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;
use tokio::sync::Notify;

use super::super::id_bridge::{sdk_channel, sdk_message};
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::intent::OutboundIntent;
use crate::domain::outbound::key::OutboundOperationKey;
use crate::domain::outbound::port::{
    DispatchMessagePostError, DispatchMessagePostErrorKind, OutboundDelivery,
};
use crate::domain::outbound::result::parse_message_id;
use crate::domain::outbound::result::{DeliveredMessage, DeliveryResult};
use crate::services::discord::discord_io::{ApiSlots, rate_limit_wait};
use crate::services::discord::http::classify_discord_post_error;
use crate::services::discord::id_bridge::{channel_from_raw, message_from_raw};
use crate::services::discord::reaction_lifecycle::{
    ReactionRequest, reaction_failure, try_reaction_raw_on_channel_detailed,
    try_reaction_raw_once_on_channel_detailed,
};

fn refused(detail: String) -> DispatchMessagePostError {
    DispatchMessagePostError::new(DispatchMessagePostErrorKind::Other, detail).with_unsent(true)
}

fn unsupported(what: String) -> DispatchMessagePostError {
    refused(format!("outbound client does not support {what}"))
}

#[allow(async_fn_in_trait)]
pub(in crate::services::discord) trait DiscordOutboundClient:
    Send + Sync
{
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
    let key = raw
        .parse::<u64>()
        .map_err(|error| refused(format!("invalid Discord channel id {raw}: {error}")))?;
    channel_from_raw(key).map_err(|error| refused(error.to_string()))
}

pub(in crate::services::discord) struct SerenityOutboundClient {
    http: Arc<serenity::Http>,
    slots: Option<Arc<ApiSlots>>,
    reply_required: bool,
    pub(in crate::services::discord) task_status: Option<&'static str>,
}

impl SerenityOutboundClient {
    pub(in crate::services::discord) fn new(
        http: Arc<serenity::Http>,
        slots: Arc<ApiSlots>,
    ) -> Self {
        Self {
            slots: Some(slots),
            ..Self::unpaced(http)
        }
    }

    pub(super) fn unpaced(http: Arc<serenity::Http>) -> Self {
        Self {
            http,
            slots: None,
            reply_required: false,
            task_status: None,
        }
    }

    async fn pace(&self, channel: ChannelId) {
        if let Some(slots) = &self.slots {
            rate_limit_wait(slots, channel).await;
        }
    }

    pub(super) async fn remove(&self, channel: ChannelId, id: MessageId) -> serenity::Result<()> {
        self.pace(channel).await;
        delete_channel_message(&self.http, channel, id).await
    }

    async fn delete(&self, message: &DiscordOutboundMessage, id: MessageId) -> DeliveryResult {
        let Err(error) = self.remove(message.target, id).await else {
            return sent(message, Vec::new());
        };
        let reason = error.to_string();
        let unsent = certainly_unsent(&error);
        if is_unknown_message(&error) {
            DeliveryResult::ConfirmedMissing { reason }
        } else if channel_unavailable(&error) {
            DeliveryResult::PermanentFailure { reason, unsent }
        } else {
            DeliveryResult::TransientFailure { reason, unsent }
        }
    }

    async fn react(&self, message: &DiscordOutboundMessage) -> DeliveryResult {
        let OutboundOperationKey::React {
            message_id,
            emoji,
            add,
            observe,
            parent_retry,
        } = message.operation
        else {
            return sent(message, Vec::new());
        };
        #[cfg(any(test, feature = "test-support"))]
        assert!(
            self.http.ratelimiter.is_none()
                && self
                    .http
                    .proxy
                    .as_deref()
                    .and_then(|url| url.strip_prefix("http://"))
                    .and_then(|host| host.parse::<std::net::SocketAddr>().ok())
                    .is_some_and(|address| address.ip().is_loopback())
        );
        let source = message.idempotency.correlation_id.as_str();
        let request = ReactionRequest {
            emoji,
            add,
            source,
            observe,
        };
        let (channel, id) = (message.target, message_id);
        let result = if parent_retry {
            try_reaction_raw_on_channel_detailed(&self.http, channel, id, request).await
        } else {
            try_reaction_raw_once_on_channel_detailed(&self.http, (channel, channel, id), request)
                .await
        };
        match result {
            Ok(()) => sent(message, Vec::new()),
            Err(error) => reaction_failure(error.status(), error.to_string()),
        }
    }

    async fn post_with_footer(
        &self,
        message: &DiscordOutboundMessage,
        footer: &str,
    ) -> DeliveryResult {
        let footer = serenity::CreateEmbedFooter::new(footer);
        let mut create = serenity::CreateMessage::new()
            .content(&message.content)
            .embed(serenity::CreateEmbed::new().footer(footer));
        if let Some(nonce) = &message.create_nonce {
            create = create
                .nonce(serenity::model::channel::Nonce::String(nonce.clone()))
                .enforce_nonce(true);
        }
        self.pace(message.target).await;
        match dispatch_channel_message(&self.http, message.target, create).await {
            Ok(posted) => {
                let id = posted.id.get().to_string();
                sent(
                    message,
                    vec![DeliveredMessage::single_raw(message.target, id)],
                )
            }
            Err(error) => post_failure_result(classify_discord_post_error(error)),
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
        let mut message = crate::services::discord::http::text_message(None)
            .content(content)
            .allowed_mentions(crate::services::discord::http::relay_allowed_mentions());
        if let Some(nonce) = nonce {
            message = message
                .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
                .enforce_nonce(true);
        }
        if let Some((reference_channel, reference_message)) = reference {
            message = message.reference_message(
                serenity::MessageReference::from((
                    sdk_channel(reference_channel),
                    sdk_message(reference_message),
                ))
                .fail_if_not_exists(self.reply_required),
            );
        }
        self.pace(channel_id).await;
        if let Some(status) = self.task_status {
            let mut payload = task_card(content, status);
            if let Some(nonce) = nonce {
                payload["nonce"] = serde_json::json!(nonce);
                payload["enforce_nonce"] = serde_json::json!(true);
            }
            return post_message(&self.http, channel_id, payload)
                .await
                .map(|m| m.id.to_string())
                .map_err(classify_discord_post_error);
        }
        post_message(&self.http, channel_id, message)
            .await
            .map(|message| message.id.get().to_string())
            .map_err(classify_discord_post_error)
    }
}

fn task_card(content: &str, status: &str) -> serde_json::Value {
    serde_json::json!(super::super::status_panel_orphan_store::subagent_message(
        content, status, None
    ))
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
        let message_id = parse_message_id(message_id).map_err(refused)?;
        self.pace(channel_id).await;
        if let Some(status) = self.task_status {
            let mut payload = task_card(content, status);
            payload["content"] = serde_json::Value::Null;
            return dispatch_channel_edit(&self.http, channel_id, message_id, payload)
                .await
                .map(|m| m.id.to_string())
                .map_err(classify_discord_post_error);
        }
        let edit = serenity::EditMessage::new()
            .suppress_embeds(true)
            .content(content)
            .allowed_mentions(crate::services::discord::http::relay_allowed_mentions());
        dispatch_channel_edit(&self.http, channel_id, message_id, edit)
            .await
            .map(|message| message.id.get().to_string())
            .map_err(classify_discord_post_error)
    }
}

impl OutboundDelivery for SerenityOutboundClient {
    fn deliver(&self, intent: OutboundIntent) -> BoxFuture<'_, DeliveryResult> {
        let policy = intent.policy;
        let client = Self {
            http: self.http.clone(),
            slots: self.slots.clone().filter(|_| policy.paced),
            reply_required: policy.reply_required,
            task_status: self.task_status,
        };
        Box::pin(async move {
            let footer = intent.footer.clone();
            let message = DiscordOutboundMessage::from(intent);
            match (message.operation, footer) {
                (OutboundOperationKey::Delete { message_id }, _) => {
                    client.delete(&message, message_id).await
                }
                (OutboundOperationKey::React { .. }, _) => client.react(&message).await,
                (_, Some(footer)) => client.post_with_footer(&message, &footer).await,
                _ => deliver_outbound(&client, super::shared_outbound_deduper(), message).await,
            }
        })
    }
}

pub(super) fn channel_unavailable(error: &serenity::Error) -> bool {
    matches!(error, serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
        if response.status_code.as_u16() == 403
            || (response.status_code.as_u16() == 404 && response.error.code == 10003))
}

fn sent(message: &DiscordOutboundMessage, messages: Vec<DeliveredMessage>) -> DeliveryResult {
    DeliveryResult::Sent {
        dedup_key: message.dedup_key(),
        messages,
    }
}

fn parse_reference(
    raw_channel: &str,
    raw_message: &str,
) -> Result<(ChannelId, MessageId), DispatchMessagePostError> {
    let channel = parse_channel_id(raw_channel)?;
    let message = message_from_raw(raw_message).map_err(|error| refused(error.to_string()))?;
    Ok((channel, message))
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
        if intent.reference.is_some() || intent.nonce.is_some() || intent.footer.is_some() {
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
        super::raw_message::post_raw_message_once(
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
        super::raw_message::edit_raw_message_once(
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

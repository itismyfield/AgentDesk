use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::outbound::delivery::{deliver_outbound, first_raw_message_id};
use super::outbound::message::{
    DiscordOutboundMessage, OutboundOperation, OutboundReferenceContext, OutboundTarget,
};
use super::outbound::policy::DiscordOutboundPolicy;
use super::outbound::{
    DiscordOutboundClient, parse_channel_id, post_serenity_message_with_nonce,
    shared_outbound_deduper,
};
use super::{
    QueuedCardDisposition, QueuedCardTeardown, SharedData, queued_card_gate, rate_limit_wait,
};
use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};
use crate::domain::outbound::result::DeliveryResult;

mod outbound_messages;
pub use self::outbound_messages::{
    ClassifiedOutboundEditError, ClassifiedOutboundPostError, edit_intake_placeholder,
    edit_outbound_message, edit_outbound_message_classified, send_intake_placeholder,
    send_outbound_message_with_nonce_classified,
};
use outbound_messages::outbound_delivery_error;

pub type GatewayFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[allow(dead_code)]
/// A synthetic id's edit error, classified like Discord's own missing message.
pub(in crate::services::discord) const SYNTHETIC_MESSAGE_EDIT_ERROR: &str =
    "Unknown Message: synthetic id has no Discord message";

pub trait TurnGateway: Send + Sync {
    /// Send guidance with a Discord nonce when the gateway supports it.
    fn send_notice_with_nonce<'a>(
        &'a self,
        _channel_id: ChannelId,
        _content: &'a str,
        _nonce: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, ClassifiedOutboundPostError>> {
        Box::pin(async {
            Err(ClassifiedOutboundPostError::Permanent(
                "gateway does not support posting a notice with a nonce".into(),
            ))
        })
    }

    fn edit_message<'a>(
        &'a self,
        channel_id: ChannelId,
        message_id: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>>;
}

pub struct DiscordGateway {
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
}

#[derive(Clone)]
struct SerenityTurnOutboundClient {
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
}

impl DiscordGateway {
    pub fn new(http: Arc<serenity::Http>, shared: Arc<SharedData>) -> Self {
        Self { http, shared }
    }
}

fn parse_message_id(message_id: &str) -> Result<MessageId, String> {
    message_id
        .parse::<u64>()
        .map(MessageId::new)
        .map_err(|error| format!("invalid Discord message id {message_id}: {error}"))
}

fn outbound_policy() -> DiscordOutboundPolicy {
    DiscordOutboundPolicy::preserve_inline_content().without_idempotency()
}

fn gateway_outbound_message(
    channel_id: ChannelId,
    content: impl Into<String>,
) -> DiscordOutboundMessage {
    DiscordOutboundMessage::new(
        format!("gateway:{}", channel_id.get()),
        "gateway:no-idempotency",
        content,
        OutboundTarget::Channel(channel_id),
        outbound_policy(),
    )
}

fn task_card_outbound_message(
    channel_id: ChannelId,
    content: &str,
    nonce: &str,
) -> DiscordOutboundMessage {
    gateway_outbound_message(channel_id, content).with_create_nonce(nonce, true)
}

impl DiscordOutboundClient for SerenityTurnOutboundClient {
    async fn post_message(
        &self,
        target_channel: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        rate_limit_wait(&self.shared, channel_id).await;
        channel_id.send_message(
                &self.http,
                crate::services::discord::http::text_message()
                    .content(content)
                    .allowed_mentions(
                        crate::services::message_outbox::mentions::relay_allowed_mentions(),
                    ),
            )
        .await
        .map(|message| message.id.get().to_string())
        .map_err(super::http::classify_discord_post_error)
    }

    async fn post_message_with_reference(
        &self,
        target_channel: &str,
        content: &str,
        reference_channel: &str,
        reference_message: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        let reference_channel_id = parse_channel_id(reference_channel)?;
        let reference_message_id = parse_message_id(reference_message).map_err(|error| {
            DispatchMessagePostError::new(DispatchMessagePostErrorKind::Other, error)
        })?;
        rate_limit_wait(&self.shared, channel_id).await;
        // Degrade to a normal (non-reply) send when the referenced message no
        // longer exists. This also hardens every reply against a since-deleted
        // target.
        channel_id.send_message(
                &self.http,
                crate::services::discord::http::text_message()
                    .reference_message(
                        serenity::MessageReference::from((
                            reference_channel_id,
                            reference_message_id,
                        ))
                        .fail_if_not_exists(false),
                    )
                    .content(content)
                    .allowed_mentions(
                        crate::services::message_outbox::mentions::relay_allowed_mentions(),
                    ),
            )
        .await
        .map(|message| message.id.get().to_string())
        .map_err(super::http::classify_discord_post_error)
    }

    async fn post_message_with_nonce(
        &self,
        target_channel: &str,
        content: &str,
        nonce: &str,
        enforce_nonce: bool,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        post_serenity_message_with_nonce(
            &self.http,
            &self.shared,
            channel_id,
            content,
            None,
            nonce,
            enforce_nonce,
        )
        .await
        .map_err(super::http::classify_discord_post_error)
    }

    async fn post_message_with_reference_and_nonce(
        &self,
        target_channel: &str,
        content: &str,
        reference_channel: &str,
        reference_message: &str,
        nonce: &str,
        enforce_nonce: bool,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        let reference_channel_id = parse_channel_id(reference_channel)?;
        let reference_message_id = parse_message_id(reference_message).map_err(|error| {
            DispatchMessagePostError::new(DispatchMessagePostErrorKind::Other, error)
        })?;
        post_serenity_message_with_nonce(
            &self.http,
            &self.shared,
            channel_id,
            content,
            Some((reference_channel_id, reference_message_id)),
            nonce,
            enforce_nonce,
        )
        .await
        .map_err(super::http::classify_discord_post_error)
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
        rate_limit_wait(&self.shared, channel_id).await;
        channel_id.edit_message(
                &self.http,
                message_id,
                serenity::EditMessage::new()
                    .suppress_embeds(true)
                    .content(content)
                    .allowed_mentions(
                        crate::services::message_outbox::mentions::relay_allowed_mentions(),
                    ),
            )
        .await
        .map(|message| message.id.get().to_string())
        .map_err(super::http::classify_discord_post_error)
    }
}

/// Drain non-head merged-source mappings, preserving the head and cards with surviving owners.
/// Return teardown tokens so the caller performs guarded HTTP deletions.
pub async fn drain_merged_queued_placeholders(
    shared: &SharedData,
    channel_id: ChannelId,
    head_message_id: MessageId,
    source_message_ids: &[MessageId],
) -> Vec<QueuedCardTeardown> {
    // codex review round-4 P2 + round-5 P2: serialize the merged-source
    // drain with every other `queued_placeholders` mutation on the same
    // channel via the per-channel async persistence mutex. Otherwise an
    // `insert_queued_placeholder` for the head id could race this drain and
    // let the older snapshot overwrite the newer disk file, resurrecting
    // non-head source mappings on restart. The lock is async so this helper
    // can be safely awaited from both the live dispatch path and the
    // restart-induced kickoff path (round-5 P2 finding 3) without blocking
    // the runtime worker.
    let persist_lock = shared.queued_placeholders_persist_lock(channel_id);
    let _persist_guard = persist_lock.lock().await;
    let mut to_delete = Vec::new();
    let mut mutated = false;
    // #5035: complete departing hint (head ∪ sources) — re-key ordering only.
    let departing: Vec<MessageId> = std::iter::once(head_message_id)
        .chain(source_message_ids.iter().copied())
        .collect();
    for message_id in source_message_ids {
        if *message_id == head_message_id {
            continue;
        }
        if let Some((_, placeholder_msg_id)) = shared
            .queued
            .queued_placeholders
            .remove(&(channel_id, *message_id))
        {
            mutated = true;
            if let QueuedCardDisposition::Released(teardown) =
                queued_card_gate::release_or_rekey_locked(
                    shared,
                    channel_id,
                    placeholder_msg_id,
                    &departing,
                    &_persist_guard,
                )
                .await
            {
                to_delete.push(teardown);
            }
        }
    }
    // codex review round-3 P2: persist the write-through after the batch
    // drain so a restart sees the same state as memory.
    if mutated {
        super::queued_placeholders_store::persist_channel_from_map(
            &shared.queued.queued_placeholders,
            &shared.provider,
            &shared.token_hash,
            channel_id,
        );
    }
    to_delete
}

impl TurnGateway for DiscordGateway {
    fn send_notice_with_nonce<'a>(
        &'a self,
        channel_id: ChannelId,
        content: &'a str,
        nonce: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, ClassifiedOutboundPostError>> {
        Box::pin(send_outbound_message_with_nonce_classified(
            self.http.clone(),
            self.shared.clone(),
            channel_id,
            content,
            nonce,
        ))
    }

    fn edit_message<'a>(
        &'a self,
        channel_id: ChannelId,
        message_id: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // A synthetic id is a turn's in-memory absence: there is no message to edit.
            if super::synthetic_headless_message_id::is_synthetic_headless_message_id_raw(
                message_id.get(),
            ) {
                return Err(SYNTHETIC_MESSAGE_EDIT_ERROR.to_string());
            }
            let client = SerenityTurnOutboundClient {
                http: self.http.clone(),
                shared: self.shared.clone(),
            };
            let msg = gateway_outbound_message(channel_id, content)
                .with_operation(OutboundOperation::Edit { message_id });
            outbound_delivery_error(
                deliver_outbound(&client, shared_outbound_deduper(), msg, None).await,
            )
            .map(|_| ())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_notification_card_outbound_message_enforces_nonce_reconciliation() {
        let message = task_card_outbound_message(ChannelId::new(4_055), "card", "adktn123");
        assert_eq!(message.create_nonce.as_deref(), Some("adktn123"));
        assert!(
            message.enforce_nonce,
            "ambiguous task-card retries must ask Discord to return the same message"
        );
    }
}

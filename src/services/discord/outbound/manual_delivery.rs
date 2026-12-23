use std::ops::ControlFlow::{self, Break, Continue};
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, CreateMessage};
use sqlx::PgPool;

use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
use crate::domain::bot_role::UtilityBotRole;
pub(super) use crate::domain::outbound::key::ManualOutboundDeliveryId;
use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};
use crate::domain::outbound::result::{DeliveryResult, FallbackUsed};
use crate::services::discord::formatting::{build_long_message_attachment, split_message};
use crate::services::discord::http::{classify_discord_post_error, dispatch_channel_message};
use crate::services::discord::outbound::delivery::{
    deliver_outbound as deliver_v3_outbound, first_raw_message_id,
};
use crate::services::discord::outbound::message::{DiscordOutboundMessage};
use crate::services::discord::outbound::policy::DiscordOutboundPolicy;
use super::transport::parse_channel_id;
use crate::services::discord::outbound::{
    DISCORD_HARD_LIMIT_CHARS, DiscordOutboundClient, OutboundDedupClaim,
    OutboundDedupReservation, OutboundDedupWait, OutboundDeduper, outbound_fingerprint,
};

#[cfg(test)]
mod discord_units_tests;
mod headless_nonce;
mod resolved;
mod routine_incident_nonce;
#[cfg(test)]
use resolved::send_resolved_manual_message;
pub(super) use resolved::{
    ManualNotification, ResolvedManualMessage, send_authorized_manual_message,
};
mod image_delivery;
#[cfg(test)]
pub(super) mod image_delivery_tests;
#[cfg(test)]
mod production_nonce_tests;

fn manual_delivery_log_emoji(bot: &str) -> &'static str {
    match UtilityBotRole::from_alias(bot) {
        Some(UtilityBotRole::Notify) => "🔔",
        Some(UtilityBotRole::Command) | None => "📨",
    }
}

fn synthetic_routine_pair<'a>(
    channel_id_raw: u64,
    message_id: &'a str,
    content: &'a str,
    source_label: Option<&str>,
) -> (String, String, &'a str) {
    let label = source_label
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("routine");
    (
        format!("manual-discord:{channel_id_raw}:{message_id}"),
        format!("(routine {label} posted)"),
        content,
    )
}

async fn record_manual_message_transcript(
    pg_pool: Option<&PgPool>,
    channel_id_raw: u64,
    message_id: &str,
    content: &str,
    source_label: Option<&str>,
) {
    let (turn_id, user_message, assistant_message) =
        synthetic_routine_pair(channel_id_raw, message_id, content, source_label);
    let channel_id = channel_id_raw.to_string();
    let source_label = source_label
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let entry = PersistSessionTranscript {
        turn_id: &turn_id,
        session_key: None,
        channel_id: Some(&channel_id),
        agent_id: source_label,
        provider: Some("routine"),
        dispatch_id: None,
        user_message: &user_message,
        assistant_message,
        events: &[],
        duration_ms: None,
        turn_started_at_millis: None,
    };
    if let Err(error) = persist_turn_db(pg_pool, entry).await {
        tracing::warn!(
            channel_id = channel_id_raw,
            message_id,
            error = %error,
            "manual Discord message delivered but transcript persistence failed"
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ManualDeliveryOutcome {
    Sent {
        message_id: String,
        delivery: Option<&'static str>,
    },
    Failed {
        detail: String,
    },
    Conflict {
        detail: String,
    },
    Refused {
        detail: String,
    },
}

impl ManualDeliveryOutcome {
    fn from_post_error(error: DispatchMessagePostError) -> Self {
        let detail = error.to_string();
        if error.is_transient() {
            Self::Failed { detail }
        } else {
            Self::Refused { detail }
        }
    }

    pub(super) fn failure_status(&self) -> &'static str {
        match self {
            Self::Conflict { .. } => "409 Conflict",
            Self::Refused { .. } => "422 Unprocessable Entity",
            _ => "500 Internal Server Error",
        }
    }
}

#[derive(Clone)]
pub(super) struct SerenityManualOutboundClient {
    pub(super) http: Arc<serenity::Http>,
    pub(super) untrusted_text: bool,
}

impl DiscordOutboundClient for SerenityManualOutboundClient {
    async fn post_message(
        &self,
        target_channel: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        dispatch_channel_message(
            &self.http,
            channel_id,
            CreateMessage::new().content(content),
        )
        .await
        .map(|message| message.id.get().to_string())
        .map_err(classify_discord_post_error)
    }

    async fn post_message_with_nonce(
        &self,
        target_channel: &str,
        content: &str,
        nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        crate::services::discord::http::dispatch_channel_message_with_policy(
            &self.http,
            channel_id,
            CreateMessage::new()
                .content(content)
                .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
                .enforce_nonce(true),
            self.untrusted_text,
        )
        .await
        .map(|message| message.id.get().to_string())
        .map_err(classify_discord_post_error)
    }
}

pub(super) trait ManualOutboundClient: DiscordOutboundClient {
    async fn post_binary_attachment(
        &self,
        target_channel: &str,
        content: &str,
        attachment: crate::services::message_outbox::OutboxAttachment<'_>,
        nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let _ = (target_channel, content, attachment, nonce);
        Err(DispatchMessagePostError::new(
            DispatchMessagePostErrorKind::Other,
            "binary attachment transport is unavailable".to_string(),
        ))
    }

    async fn post_text_attachment(
        &self,
        target_channel: &str,
        content: &str,
        summary: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String, DispatchMessagePostError>;
}

impl ManualOutboundClient for SerenityManualOutboundClient {
    async fn post_binary_attachment(
        &self,
        target_channel: &str,
        content: &str,
        attachment: crate::services::message_outbox::OutboxAttachment<'_>,
        nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        self.post_image(target_channel, content, attachment, nonce)
            .await
    }

    async fn post_text_attachment(
        &self,
        target_channel: &str,
        content: &str,
        summary: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String, DispatchMessagePostError> {
        let channel_id = parse_channel_id(target_channel)?;
        let (inline, attachment) = build_long_message_attachment(content, summary);
        let mut message = CreateMessage::new().content(inline).add_file(attachment);
        if let Some(nonce) = nonce {
            message = message
                .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
                .enforce_nonce(true);
        }
        self.post_attachment(channel_id, message).await
    }
}

async fn deliver_manual_notification<C: ManualOutboundClient>(
    client: &C,
    dedup: &OutboundDeduper,
    notification: ManualNotification<'_>,
) -> ManualDeliveryOutcome {
    let ManualNotification {
        channel_id,
        content,
        bot,
        source,
        summary,
        delivery_id,
        headless_nonce_enabled,
        attachment,
    } = notification;
    let reservation = match reserve_manual_delivery(dedup, notification).await {
        Continue(reservation) => reservation,
        Break(outcome) => return outcome,
    };
    let create_nonce = delivery_id.and_then(|delivery_id| {
        headless_nonce::headless_delivery_nonce(headless_nonce_enabled, source, delivery_id)
    });
    let content_len = crate::services::discord::formatting::discord_message_units(content);
    let result = if let Some(attachment) = attachment {
        image_delivery::deliver(client, notification, attachment).await
    } else if content_len > DISCORD_HARD_LIMIT_CHARS {
        deliver_oversize(
            client,
            reservation.as_ref(),
            channel_id,
            bot,
            content,
            summary,
            create_nonce.as_deref(),
        )
        .await
    } else {
        let target = match parse_channel_id(channel_id) {
            Ok(channel) => channel,
            Err(error) => return ManualDeliveryOutcome::from_post_error(error),
        };
        deliver_manual_v3_text(
            client,
            dedup,
            target,
            content,
            summary,
            create_nonce,
        )
        .await
    };
    finish_manual_delivery(reservation, result)
}

async fn reserve_manual_delivery(
    dedup: &OutboundDeduper,
    notification: ManualNotification<'_>,
) -> ControlFlow<ManualDeliveryOutcome, Option<OutboundDedupReservation>> {
    use sha2::{Digest, Sha256};
    let ManualNotification {
        channel_id,
        content,
        bot,
        source,
        summary,
        delivery_id,
        headless_nonce_enabled,
        attachment,
    } = notification;
    let Some(id) = delivery_id else {
        return Continue(None);
    };
    let key = format!(
        "manual:{}",
        serde_json::json!([bot, channel_id, id.correlation_id, id.semantic_event_id])
    );
    let image = attachment.map(|a| (a.filename, a.content_type));
    let mut digest = Sha256::new();
    digest.update(
        serde_json::json!([content, source, summary, headless_nonce_enabled, image]).to_string(),
    );
    if let Some(image) = attachment {
        digest.update(image.data);
    }
    let plan = digest.finalize().into();
    let message_id = loop {
        let Some(claim) = dedup.reserve_plan(&key, Some(plan)) else {
            return Break(ManualDeliveryOutcome::Conflict {
                detail: "delivery ID already bound to another plan".into(),
            });
        };
        let status = match claim {
            OutboundDedupClaim::Reserved(reservation) => return Continue(Some(reservation)),
            OutboundDedupClaim::Duplicate(message_id) => OutboundDedupWait::Delivered(message_id),
            OutboundDedupClaim::InFlight(in_flight) => {
                in_flight.wait_for_delivery(Duration::from_secs(5)).await
            }
        };
        match status {
            OutboundDedupWait::Delivered(message_id) => break message_id,
            OutboundDedupWait::Released => continue,
            OutboundDedupWait::TimedOut => {
                return Break(ManualDeliveryOutcome::Failed {
                    detail: "delivery in_flight without a confirmed receipt".into(),
                });
            }
        }
    };
    Break(ManualDeliveryOutcome::Sent {
        message_id,
        delivery: Some("duplicate"),
    })
}

/// A durable caller supplies the nonce of its historical event; an empty receipt is not a send.
pub(super) async fn post_with_stored_nonce<C: DiscordOutboundClient>(
    client: &C,
    channel: ChannelId,
    content: &str,
    nonce: &str,
) -> Result<String, String> {
    let id = format!("stored-nonce:{nonce}");
    let message = DiscordOutboundMessage::new(
        id.clone(),
        id,
        content,
        channel,
        DiscordOutboundPolicy::preserve_inline_content(),
    )
    .with_create_nonce(nonce);
    let dedup = crate::services::discord::outbound::shared_outbound_deduper();
    match deliver_v3_outbound(client, dedup, message).await {
        DeliveryResult::Sent { messages, .. } | DeliveryResult::Fallback { messages, .. } => {
            first_raw_message_id(&messages)
        }
        DeliveryResult::Duplicate {
            existing_messages, ..
        } => first_raw_message_id(&existing_messages),
        DeliveryResult::Skip { reason }
        | DeliveryResult::TransientFailure { reason }
        | DeliveryResult::PermanentFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason } => return Err(reason),
    }
    .filter(|id| !id.trim().is_empty())
    .ok_or_else(|| "Discord accepted the notice without a message receipt".to_string())
}

async fn deliver_manual_v3_text<C: DiscordOutboundClient>(
    client: &C,
    dedup: &OutboundDeduper,
    target: ChannelId,
    content: &str,
    summary: Option<&str>,
    create_nonce: Option<String>,
) -> ManualDeliveryOutcome {
    let policy = DiscordOutboundPolicy::preserve_inline_content().without_idempotency();
    let mut outbound_msg =
        DiscordOutboundMessage::new("manual", "manual", content, target, policy);
    if let Some(nonce) = create_nonce {
        outbound_msg = outbound_msg.with_create_nonce(nonce);
    }
    if let Some(summary) = summary.map(str::trim).filter(|value| !value.is_empty()) {
        outbound_msg = outbound_msg.with_summary(summary.to_string());
    }

    match deliver_v3_outbound(client, dedup, outbound_msg).await {
        DeliveryResult::Sent { messages, .. } => ManualDeliveryOutcome::Sent {
            message_id: first_raw_message_id(&messages).unwrap_or_default(),
            delivery: None,
        },
        DeliveryResult::Fallback {
            messages,
            fallback_used,
            ..
        } => ManualDeliveryOutcome::Sent {
            message_id: first_raw_message_id(&messages).unwrap_or_default(),
            delivery: Some(match fallback_used {
                FallbackUsed::LengthCompacted => "truncated",
                FallbackUsed::MinimalFallback => "minimal_fallback",
            }),
        },
        DeliveryResult::Duplicate {
            existing_messages, ..
        } => ManualDeliveryOutcome::Sent {
            message_id: first_raw_message_id(&existing_messages).unwrap_or_default(),
            delivery: Some("duplicate"),
        },
        DeliveryResult::Skip { reason } | DeliveryResult::TransientFailure { reason } => {
            ManualDeliveryOutcome::Failed { detail: reason }
        }
        DeliveryResult::PermanentFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason } => {
            ManualDeliveryOutcome::Refused { detail: reason }
        }
    }
}

fn finish_manual_delivery(
    reservation: Option<OutboundDedupReservation>,
    result: ManualDeliveryOutcome,
) -> ManualDeliveryOutcome {
    if let ManualDeliveryOutcome::Sent { message_id, .. } = &result {
        if message_id.trim().is_empty() {
            return ManualDeliveryOutcome::Failed {
                detail: "missing Discord receipt".into(),
            };
        }
        if let Some(mut reservation) = reservation {
            reservation.record(message_id);
        }
    }
    result
}

async fn deliver_oversize<C: ManualOutboundClient>(
    client: &C,
    reservation: Option<&OutboundDedupReservation>,
    channel_id: &str,
    bot: &str,
    content: &str,
    summary: Option<&str>,
    create_nonce: Option<&str>,
) -> ManualDeliveryOutcome {
    if UtilityBotRole::from_alias(bot).is_some_and(UtilityBotRole::uses_attachment_for_oversize) {
        return client
            .post_text_attachment(channel_id, content, summary, create_nonce)
            .await
            .map(|message_id| ManualDeliveryOutcome::Sent {
                message_id,
                delivery: Some("summary+txt"),
            })
            .unwrap_or_else(ManualDeliveryOutcome::from_post_error);
    }
    let mut message_id = String::new();
    let confirmed = reservation.map_or(0, |r| r.confirmed);
    for (index, chunk) in split_message(content)
        .into_iter()
        .enumerate()
        .skip(confirmed)
    {
        let posted = if let Some(base_nonce) = create_nonce {
            let nonce = outbound_fingerprint(&[base_nonce, &index.to_string()]);
            client
                .post_message_with_nonce(channel_id, &chunk, &nonce)
                .await
        } else {
            client.post_message(channel_id, &chunk).await
        };
        message_id = match posted {
            Ok(id) if !id.trim().is_empty() => id,
            Ok(_) => {
                return ManualDeliveryOutcome::Failed {
                    detail: "missing Discord receipt".into(),
                };
            }
            Err(error) => return ManualDeliveryOutcome::from_post_error(error),
        };
        if let Some(reservation) = reservation {
            reservation.confirm_chunk();
        }
    }
    ManualDeliveryOutcome::Sent {
        message_id,
        delivery: Some("chunked"),
    }
}

#[cfg(test)]
#[path = "manual_delivery/compatibility_tests.rs"]
mod manual_v3_delivery_tests;

impl SerenityManualOutboundClient {
    async fn post_attachment(
        &self,
        channel_id: ChannelId,
        message: CreateMessage,
    ) -> Result<String, DispatchMessagePostError> {
        dispatch_channel_message(&self.http, channel_id, message)
            .await
            .map(|message| message.id.get().to_string())
            .map_err(classify_discord_post_error)
    }
}

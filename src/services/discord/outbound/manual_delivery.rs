use std::ops::ControlFlow::{self, Break, Continue};
use std::sync::Arc;

use crate::domain::ids::ChannelId;
use poise::serenity_prelude as serenity;
use serenity::CreateMessage;
use sqlx::PgPool;

use super::transport::parse_channel_id;
use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::outbound::intent::notice_embed;
pub(super) use crate::domain::outbound::key::ManualOutboundDeliveryId;
use crate::domain::outbound::port::DispatchMessagePostError;
use crate::domain::outbound::result::{DeliveryResult, FallbackUsed};
use crate::services::chat::formatting::{build_long_message_attachment, split_message};
use crate::services::chat::http::{
    classify_discord_post_error, dispatch_channel_message_with_policy as post_text,
};
use crate::services::chat::outbound::delivery::{
    delivery_raw_message_id, first_raw_message_id, try_deliver_outbound,
};
use crate::services::chat::outbound::message::DiscordOutboundMessage;
use crate::services::chat::outbound::policy::DiscordOutboundPolicy;
use crate::services::chat::outbound::{
    DISCORD_HARD_LIMIT_CHARS, DiscordOutboundClient, OutboundDedupClaim, OutboundDedupReservation,
    OutboundDeduper, outbound_fingerprint,
};

#[cfg(test)]
mod discord_units_tests;
mod resolved;
mod routine_incident_nonce;
pub(super) use resolved::{
    ManualNotification, ResolvedManualMessage, send_authorized_manual_message,
};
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
        status: &'static str,
        detail: String,
    },
}

pub(super) fn post_status(
    error: &DispatchMessagePostError,
    transient: &'static str,
) -> &'static str {
    match error.http_status().map(|status| status.as_u16()) {
        Some(403) => "403 Forbidden",
        Some(404) => "404 Not Found",
        Some(409) => "409 Conflict",
        Some(429) => "429 Too Many Requests",
        Some(502) => "502 Bad Gateway",
        _ if error.is_transient() => transient,
        _ => "422 Unprocessable Entity",
    }
}

impl ManualDeliveryOutcome {
    fn from_post_error(error: DispatchMessagePostError) -> Self {
        Self::Refused {
            status: post_status(&error, "500 Internal Server Error"),
            detail: error.to_string(),
        }
    }

    pub(super) fn failure_status(&self) -> &'static str {
        match self {
            Self::Conflict { .. } => "409 Conflict",
            Self::Refused { status, .. } => status,
            _ => "500 Internal Server Error",
        }
    }
}

#[derive(Clone)]
pub(super) enum TextStyle {
    Text(bool),
    Notice(String),
}
impl TextStyle {
    pub(super) fn new(quiet: bool, title: Option<&str>) -> Self {
        title.map_or(Self::Text(quiet), |s| Self::Notice(s.into()))
    }
}
#[derive(Clone)]
pub(super) struct SerenityManualOutboundClient {
    pub(super) slots: Option<Arc<crate::services::chat::discord_io::ApiSlots>>,
    pub(super) http: Arc<serenity::Http>,
    pub(super) style: TextStyle,
    pub(super) preview_parent: Option<ChannelId>,
    pub(super) handoff: Option<HandoffPost>,
}

#[derive(Clone, Debug)]
pub struct HandoffPost {
    pool: PgPool,
    key: String,
    input: String,
    summary: String,
}

impl HandoffPost {
    pub(crate) fn new(
        pool: &PgPool,
        id: Option<ManualOutboundDeliveryId<'_>>,
        input: &str,
        summary: String,
    ) -> Self {
        let key = id.map_or_else(
            || uuid::Uuid::new_v4().simple().to_string(),
            |id| super::outbound_full_fingerprint(&[id.correlation_id, id.semantic_event_id]),
        );
        Self {
            pool: pool.clone(),
            key: key[..24].to_owned(),
            input: input.to_owned(),
            summary,
        }
    }
}

impl DiscordOutboundClient for SerenityManualOutboundClient {
    async fn post_message(
        &self,
        target_channel: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        if let Some(handoff) = &self.handoff {
            return self.post_handoff(target_channel, handoff).await;
        }
        self.post(target_channel, CreateMessage::new().content(content), false)
            .await
    }

    async fn post_message_with_nonce(
        &self,
        target_channel: &str,
        content: &str,
        nonce: &str,
    ) -> Result<String, DispatchMessagePostError> {
        if let Some(handoff) = &self.handoff {
            return self.post_handoff(target_channel, handoff).await;
        }
        let message = CreateMessage::new()
            .content(content)
            .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
            .enforce_nonce(true);
        self.post(target_channel, message, false).await
    }

    async fn post_text_attachment(
        &self,
        target_channel: &str,
        content: &str,
        summary: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String, DispatchMessagePostError> {
        if let Some(handoff) = &self.handoff {
            return self.post_handoff(target_channel, handoff).await;
        }
        let (inline, attachment) = build_long_message_attachment(content, summary);
        let mut message = CreateMessage::new().content(inline).add_file(attachment);
        if let Some(nonce) = nonce {
            message = message
                .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
                .enforce_nonce(true);
        }
        self.post(target_channel, message, false).await
    }
}

async fn deliver_manual_notification<C: DiscordOutboundClient>(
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
        routine_nonce_enabled,
    } = notification;
    let reservation = match reserve_manual_delivery(dedup, notification).await {
        Continue(reservation) => reservation,
        Break(outcome) => return outcome,
    };
    let create_nonce = delivery_id.and_then(|delivery_id| {
        routine_incident_nonce::nonce(routine_nonce_enabled, source, delivery_id)
    });
    let content_len = crate::services::chat::formatting::discord_message_units(content);
    let result = if content_len > DISCORD_HARD_LIMIT_CHARS {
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
        deliver_manual_v3_text(client, dedup, target, content, summary, create_nonce).await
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
        routine_nonce_enabled,
    } = notification;
    let Some(id) = delivery_id else {
        return Continue(None);
    };
    let key = format!(
        "manual:{}",
        serde_json::json!([bot, channel_id, id.correlation_id, id.semantic_event_id])
    );
    let mut digest = Sha256::new();
    digest.update(
        serde_json::json!([
            content,
            source,
            summary,
            routine_nonce_enabled,
            serde_json::Value::Null
        ])
        .to_string(),
    );
    match dedup.reserve(&key, Some(digest.finalize().into())).await {
        OutboundDedupClaim::Reserved(reservation) => Continue(Some(reservation)),
        OutboundDedupClaim::Duplicate(message_id) => Break(ManualDeliveryOutcome::Sent {
            message_id,
            delivery: Some("duplicate"),
        }),
        OutboundDedupClaim::Conflict => Break(ManualDeliveryOutcome::Conflict {
            detail: "delivery ID already bound to another plan".into(),
        }),
        OutboundDedupClaim::TimedOut => Break(ManualDeliveryOutcome::Failed {
            detail: "delivery in_flight without a confirmed receipt".into(),
        }),
    }
}

pub(super) async fn post_with_stored_nonce<C: DiscordOutboundClient>(
    client: &C,
    channel: ChannelId,
    content: &str,
    nonce: &str,
) -> Result<String, (&'static str, String)> {
    let id = format!("stored-nonce:{nonce}");
    let message = DiscordOutboundMessage::new(
        id.clone(),
        id,
        content,
        channel,
        DiscordOutboundPolicy::preserve_inline_content(),
    )
    .with_create_nonce(nonce);
    let dedup = crate::services::chat::outbound::shared_outbound_deduper();
    let result = try_deliver_outbound(client, dedup, message)
        .await
        .map_err(|error| {
            (
                post_status(&error, "503 Service Unavailable"),
                error.to_string(),
            )
        })?;
    if let DeliveryResult::ConfirmedMissing { reason } = result {
        return Err(("404 Not Found", reason));
    }
    if let DeliveryResult::PermanentFailure { reason, .. } = result {
        return Err(("422 Unprocessable Entity", reason));
    }
    delivery_raw_message_id(result)
        .map_err(|reason| ("503 Service Unavailable", reason))?
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| ("503 Service Unavailable", "missing Discord receipt".into()))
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
    let mut outbound_msg = DiscordOutboundMessage::new("manual", "manual", content, target, policy);
    if let Some(nonce) = create_nonce {
        outbound_msg = outbound_msg.with_create_nonce(nonce);
    }
    if let Some(summary) = summary.map(str::trim).filter(|value| !value.is_empty()) {
        outbound_msg = outbound_msg.with_summary(summary.to_string());
    }

    let result = match try_deliver_outbound(client, dedup, outbound_msg).await {
        Ok(result) => result,
        Err(error) => return ManualDeliveryOutcome::from_post_error(error),
    };
    match result {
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
        DeliveryResult::Skip { reason } | DeliveryResult::TransientFailure { reason, .. } => {
            ManualDeliveryOutcome::Failed { detail: reason }
        }
        DeliveryResult::PermanentFailure { reason, .. } => ManualDeliveryOutcome::Refused {
            status: "422 Unprocessable Entity",
            detail: reason,
        },
        DeliveryResult::ConfirmedMissing { reason } => ManualDeliveryOutcome::Refused {
            status: "404 Not Found",
            detail: reason,
        },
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

async fn deliver_oversize<C: DiscordOutboundClient>(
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

pub(crate) fn folded_item(label: &str, body: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"label":label,"expanded":false,"components":[body]})
}

impl SerenityManualOutboundClient {
    async fn post_handoff(
        &self,
        target: &str,
        handoff: &HandoffPost,
    ) -> Result<String, DispatchMessagePostError> {
        use crate::services::chat::{
            discord_a2ui::DiscordMessage,
            http::{HANDOFF_TAG, handoff_input},
            ids,
        };
        use adk_runtime::services::discord_http::rest_admission::admitted;
        use serde_json::json;
        let channel = ids::sdk_channel(parse_channel_id(target)?);
        let digest = super::outbound_full_fingerprint(&[target, &handoff.key]);
        let nonce = &digest[..24];
        let scope = format!("{channel}:{nonce}");
        let failed = |_| {
            classify_discord_post_error(serenity::Error::Other("요청 본문을 저장하지 못했어요."))
        };
        let (stored, posted) = handoff_input(&handoff.pool, &scope, Some(&handoff.input), None)
            .await
            .map_err(failed)?;
        if stored != handoff.input {
            return Err(classify_discord_post_error(serenity::Error::Other(
                "이미 다른 요청에 사용한 번호예요.",
            )));
        }
        if let Some(id) = posted {
            return Ok(id.to_string());
        }
        let row = serenity::CreateActionRow::Buttons(vec![
            serenity::CreateButton::new(format!("{HANDOFF_TAG}{nonce}"))
                .style(serenity::ButtonStyle::Secondary)
                .disabled(true)
                .label("에이전트 요청"),
        ]);
        let visible = &handoff.summary;
        let units = visible.encode_utf16().count();
        let preview: String = visible.chars().take(200).collect();
        let mut files = Vec::new();
        let body = if units > 2000 {
            files.push(serenity::CreateAttachment::bytes(
                visible.as_bytes().to_vec(),
                "request.txt",
            ));
            json!({"type":13,"file":{"url":"attachment://request.txt"}})
        } else {
            json!({"type":10,"content":visible})
        };
        let parts = if units > 400 {
            let front = json!({"type":10,"content":preview});
            let item = folded_item("전문 보기", body);
            vec![front, json!({"type":24,"items":[item]})]
        } else {
            vec![body]
        };
        let mut card = json!(DiscordMessage::container(parts, json!({"parse":[]})));
        card["components"] = json!([card["components"][0].take(), row]);
        card["nonce"] = json!(nonce);
        card["enforce_nonce"] = true.into();
        card["attachments"] = json!(files);
        let sent = admitted(
            "post",
            self.http.send_message(channel, files.clone(), &card),
        )
        .await;
        let message = match sent {
            Ok(message) => message.id.to_string(),
            Err(_) => {
                let text = CreateMessage::new()
                    .content(if files.is_empty() { visible } else { &preview })
                    .files(files)
                    .components(vec![row])
                    .nonce(serenity::model::channel::Nonce::String(nonce.to_owned()))
                    .enforce_nonce(true);
                self.post(target, text, true).await?
            }
        };
        match handoff_input(&handoff.pool, &scope, None, message.parse().ok()).await {
            Ok((_, Some(id))) => Ok(id.to_string()),
            Ok(_) => Ok(message),
            Err(error) => {
                tracing::warn!(%channel, message_id=%message, %error,"handoff posted but receipt storage failed");
                Ok(message)
            }
        }
    }

    async fn post(
        &self,
        target_channel: &str,
        message: CreateMessage,
        untrusted: bool,
    ) -> Result<String, DispatchMessagePostError> {
        use crate::services::chat::session_runtime::known_thread_parent;
        use crate::services::session_host::surface_policy::{Relation, relation};
        let channel = parse_channel_id(target_channel)?;
        if let Some(slots) = &self.slots {
            crate::services::chat::discord_io::rate_limit_wait(slots, channel).await;
        }
        let hint = self.preview_parent.filter(|_| {
            known_thread_parent(channel).is_none() && relation(channel.get()) == Relation::NotChild
        });
        let quiet = untrusted || matches!(self.style, TextStyle::Text(true));
        let posted = if let TextStyle::Notice(title) = &self.style {
            let embed = notice_embed(title);
            crate::services::chat::http::post_embedded(&self.http, channel, message, Some(&embed))
                .await
        } else {
            post_text(&self.http, channel, message, quiet, hint.or(Some(channel))).await
        };
        posted
            .map(|message| message.id.get().to_string())
            .map_err(classify_discord_post_error)
    }
}

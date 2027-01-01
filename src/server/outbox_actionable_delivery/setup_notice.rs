use super::super::outbox_worker::settle::PendingMessageOutboxRow;
use crate::db::message_outbox::setup_notice::{CLEAR, POST};
use crate::domain::channel::{MarkedMessage, NoticeMark};
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::{
    DeliveryResult, DiscordOutboundPolicy, OutboundIntent, OutboundOperationKey, OutboundTargetKey,
    intent::{direct_intent, notice_embed},
    key::outbound_fingerprint,
};
use crate::domain::provider::ProviderKind;
use crate::services::chat::queue::retained_notice::RESEND;
use crate::services::chat::status::HealthRegistry;

pub(super) async fn transport(
    registry: &HealthRegistry,
    row: &PendingMessageOutboxRow,
) -> Result<Option<MessageId>, String> {
    let proof = row.setup_proof.as_ref().ok_or("held notice not fenced")?;
    let channel: ChannelId = row
        .target
        .strip_prefix("channel:")
        .and_then(|c| c.parse().ok())
        .ok_or("invalid channel")?;
    let provider = ProviderKind::from_str(&row.bot).ok_or("invalid provider")?;
    let shared = registry
        .shared_for_provider_on_channel(&provider, channel)
        .await
        .ok_or("held notice runtime unavailable")?;
    let key = row
        .session_key
        .as_deref()
        .ok_or("missing notice identity")?;
    let anchor: Option<MessageId> = key
        .strip_prefix("retained.resend:")
        .map(|v| {
            let (anchor, claim) = v.split_once(":claim-").ok_or("invalid resend identity")?;
            claim.parse::<u64>().map_err(|_| "invalid resend claim")?;
            anchor.parse().map_err(|_| "invalid resend anchor")
        })
        .transpose()?;
    let nonce = outbound_fingerprint(&[&row.source, &row.target, key, &row.id.to_string()]);
    let fragment = format!("adk-held-{}-{nonce}", row.id);
    let clear = proof.reason_code == CLEAR;
    let mut id = proof
        .message_id
        .as_deref()
        .map(str::parse::<MessageId>)
        .transpose()
        .map_err(|_| "invalid stored notice receipt")?;
    if proof.attempted && (clear || id.is_none()) {
        let earliest = proof
            .created_at
            .timestamp_millis()
            .saturating_sub(1_420_070_400_000 + 60_000)
            .max(0) as u64;
        let floor = MessageId::new((earliest << 22).max(1));
        let query = MarkedMessage {
            channel,
            after: anchor.map_or(floor, |id| id.max(floor)),
            mark: NoticeMark::Setup {
                fragment: fragment.clone(),
                id,
            },
        };
        id = match (shared.messenger(channel).marked_message)(&shared.http, query).await {
            Ok(id) => id,
            Err((_, true)) if clear => return Ok(None),
            Err((why, _)) => return Err(why),
        };
    }
    if clear {
        if let Some(message_id) = id {
            let op = OutboundOperationKey::Delete { message_id };
            match shared
                .outbound(channel)?
                .deliver(direct_intent(channel, "", false).with_operation(op))
                .await
            {
                DeliveryResult::Sent { .. }
                | DeliveryResult::ConfirmedMissing { .. }
                | DeliveryResult::PermanentFailure { .. } => {}
                _ => return Err("held notice removal not confirmed".into()),
            }
        } else if proof.message_id.is_none() && !proof.empty_history_can_settle {
            return Err("held notice absence is not confirmed yet".into());
        }
        return Ok(None);
    }
    if let Some(id) = id {
        return Ok(Some(id));
    }
    let guild = shared
        .channel(channel)
        .await?
        .map_or_else(|| "@me".to_owned(), |c| c.guild_id.to_string());
    let path = anchor.map(|id| format!("/{id}")).unwrap_or_default();
    let mut embed = notice_embed("전달 상태");
    embed["url"] =
        format!("https://discord.com/channels/{guild}/{channel}{path}#{fragment}").into();
    let intent = OutboundIntent {
        embed: Some(embed),
        reference: anchor.map(|a| (channel, a)),
        nonce: Some(nonce),
        ..OutboundIntent::new(
            if anchor.is_some() { RESEND } else { POST },
            fragment,
            row.content.as_str(),
            OutboundTargetKey::channel(channel.get()),
            DiscordOutboundPolicy::preserve_inline_content(),
        )
    };
    shared
        .deliver(intent)
        .await?
        .map(Some)
        .ok_or_else(|| "held notice has no transport receipt".into())
}

use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::delegation_card::AWAY;
use crate::services::chat::queue::retained_notice;
use crate::services::chat::status::HealthRegistry;
use crate::services::message_outbox::forward_exhausted;
use crate::services::message_outbox::recovery_refusal::{CORRELATION, REASON, SOURCE};

const UNAVAILABLE: &str = "refusal notice runtime unavailable or ambiguous";

pub async fn deliver(
    registry: &HealthRegistry,
    (source, reason): (&str, Option<&str>),
    (target, bot): (&str, &str),
    (content, key): (&str, Option<&str>),
) -> Option<(String, String)> {
    let (correlation, title) = match (source, reason?) {
        (SOURCE, REASON) => (CORRELATION, "전달 확인"),
        (forward_exhausted::SOURCE, forward_exhausted::REASON) => {
            (forward_exhausted::CORRELATION, "전달 확인")
        }
        (
            forward_exhausted::SOURCE,
            code @ (forward_exhausted::OWNER_LOSS | forward_exhausted::OWNER_LOSS_RESEND),
        ) => (code, "다시 보내기"),
        (retained_notice::SOURCE, retained_notice::RESEND) => {
            (retained_notice::RESEND, "전달 상태")
        }
        _ => return None,
    };
    let result: Result<MessageId, String> = async {
        let channel = target
            .strip_prefix("channel:")
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|id| *id > 0)
            .ok_or("refusal notice needs an exact channel")?;
        let (anchor, claim) = key
            .and_then(|key| key.strip_prefix(&format!("{correlation}:")))
            .and_then(|key| key.split_once(":claim-"))
            .ok_or("refusal notice identity missing")?;
        let anchor = anchor
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or("refusal notice anchor invalid")?;
        let claim = claim.parse::<u64>().map_err(|error| error.to_string())?;
        let provider = ProviderKind::from_str(bot).ok_or("refusal notice provider invalid")?;
        let channel = ChannelId::new(channel);
        let shared = registry
            .shared_for_provider_on_channel(&provider, channel)
            .await
            .ok_or(UNAVAILABLE)?;
        let event = format!("claim-{claim}");
        shared
            .lifecycle_notice(
                channel,
                Some(MessageId::new(anchor)),
                content,
                correlation.into(),
                event,
                Some(title),
            )
            .await?
            .ok_or_else(|| "refusal notice has no delivery proof".to_string())
    }
    .await;
    Some(match result {
        Ok(id) => (
            "200 OK".into(),
            serde_json::json!({"ok":true,"message_id":id.get().to_string()}).to_string(),
        ),
        Err(error) if error == UNAVAILABLE => (AWAY.into(), error),
        Err(error) => ("503 Service Unavailable".into(), error),
    })
}

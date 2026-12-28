use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::discord::shared_state::health_ports::ChannelRuntimeLookup;
use crate::services::message_outbox::forward_exhausted;
use crate::services::message_outbox::recovery_refusal::{CORRELATION, REASON, SOURCE};

pub async fn deliver(
    registry: &impl ChannelRuntimeLookup,
    (source, reason): (&str, Option<&str>),
    (target, bot): (&str, &str),
    (content, key): (&str, Option<&str>),
) -> Option<(String, String)> {
    let correlation = match (source, reason?) {
        (SOURCE, REASON) => CORRELATION,
        (forward_exhausted::SOURCE, forward_exhausted::REASON) => forward_exhausted::CORRELATION,
        _ => return None,
    };
    let result = async {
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
            .ok_or("refusal notice runtime unavailable or ambiguous")?;
        let event = format!("claim-{claim}");
        shared
            .lifecycle_notice(
                channel,
                Some(MessageId::new(anchor)),
                content,
                correlation.into(),
                event,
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
        Err(error) => ("503 Service Unavailable".into(), error),
    })
}

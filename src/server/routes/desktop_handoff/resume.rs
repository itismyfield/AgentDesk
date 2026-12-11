use serde_json::json;

use super::store::{Resume, ResumeTarget};
use crate::domain::human_input::HumanInputDelivery;
use crate::server::routes::agents_turn_deliver::deliver_without_origin;
use crate::services::discord::health::{HealthRegistry, HumanInputRequest};

pub(super) async fn deliver(registry: Option<&HealthRegistry>, resume: ResumeTarget) -> Resume {
    let Some(registry) = registry else {
        return Resume::Failed("runtime_unavailable");
    };
    let target = resume.target;
    let source = "handoff";
    let request = HumanInputRequest {
        channel_id: poise::serenity_prelude::ChannelId::new(target.channel_id),
        provider: target.provider,
        text: resume.text,
        author_id: resume.author,
        source: source.into(),
        metadata: Some(json!({"human_input": {
            "source": source, "author_discord_user_id": resume.author.to_string(),
        }})),
        channel_name_hint: (target.thread.is_none()
            && !target.primary_channel.chars().all(|ch| ch.is_ascii_digit()))
        .then_some(target.primary_channel),
    };
    match deliver_without_origin(registry, target.thread.as_ref(), request).await {
        Ok(
            HumanInputDelivery::Started { .. }
            | HumanInputDelivery::Queued { .. }
            | HumanInputDelivery::Injected { .. },
        ) => Resume::Delivered,
        Ok(HumanInputDelivery::Unconfirmed { .. }) => Resume::Failed("inject_unconfirmed"),
        Err(error) => Resume::Failed(error.kind()),
    }
}

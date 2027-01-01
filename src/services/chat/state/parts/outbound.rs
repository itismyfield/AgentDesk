use std::sync::Arc;

use super::SharedData;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::intent::direct_intent;
use crate::domain::outbound::key::{OutboundTargetKey, outbound_fingerprint};
use crate::domain::outbound::result::delivery_message_id;
use crate::domain::outbound::{DiscordOutboundPolicy, OutboundDelivery, OutboundIntent};

impl SharedData {
    pub fn outbound(&self, channel: ChannelId) -> Result<Arc<dyn OutboundDelivery>, String> {
        (self.messenger(channel).outbound)(self, None).ok_or_else(|| "no http".to_string())
    }

    pub async fn deliver(&self, intent: OutboundIntent) -> Result<Option<MessageId>, String> {
        let OutboundTargetKey::Channel { channel } = intent.target;
        delivery_message_id(self.outbound(channel)?.deliver(intent).await)
    }

    pub async fn say(&self, channel: ChannelId, content: &str, paced: bool) -> Result<(), String> {
        let intent = direct_intent(channel, content, paced);
        self.deliver(intent).await.map(drop)
    }
    pub async fn say_notice(
        &self,
        channel: ChannelId,
        content: &str,
        paced: bool,
        title: &str,
    ) -> Result<(), String> {
        self.deliver(direct_intent(channel, content, paced).notice(title))
            .await
            .map(drop)
    }

    pub async fn lifecycle_notice(
        &self,
        channel: ChannelId,
        reply_to: Option<MessageId>,
        content: &str,
        correlation_id: String,
        semantic_event_id: String,
        title: Option<&str>,
    ) -> Result<Option<MessageId>, String> {
        let (correlation, event) = (correlation_id.as_str(), semantic_event_id.as_str());
        let nonce = match reply_to {
            Some(message) => {
                referenced_lifecycle_notice_nonce(channel, message, correlation, event)
            }
            None => outbound_fingerprint(&[
                "unreferenced-lifecycle-notice",
                &channel.get().to_string(),
                correlation,
                event,
            ]),
        };
        self.deliver(OutboundIntent {
            embed: title.map(crate::domain::outbound::intent::notice_embed),
            reference: reply_to.map(|message| (channel, message)),
            nonce: Some(nonce),
            ..OutboundIntent::new(
                correlation_id,
                semantic_event_id,
                content,
                OutboundTargetKey::channel(channel.get()),
                DiscordOutboundPolicy::preserve_inline_content(),
            )
        })
        .await
    }
}

pub fn referenced_lifecycle_notice_nonce(
    channel_id: ChannelId,
    reference_message_id: MessageId,
    correlation_id: &str,
    semantic_event_id: &str,
) -> String {
    outbound_fingerprint(&[
        "referenced-lifecycle-notice",
        &channel_id.get().to_string(),
        &reference_message_id.get().to_string(),
        correlation_id,
        semantic_event_id,
    ])
}

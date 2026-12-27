use std::sync::Arc;

use poise::serenity_prelude as serenity;

use crate::services::discord::SharedData;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_REPLY_DELIVERIES: std::cell::RefCell<Vec<(ReactionControlReplyReason, String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReactionControlReplyReason {
    QueuedCardPostFailed,
    QueueReactionFailed,
}

impl ReactionControlReplyReason {
    pub fn key(self) -> &'static str {
        match self {
            Self::QueuedCardPostFailed => "queued_card_post_failed",
            Self::QueueReactionFailed => "queue_reaction_failed",
        }
    }
}

pub async fn ensure_queue_reaction_or_fallback_http(
    http: &Arc<serenity::http::Http>,
    channel_id: serenity::ChannelId,
    shared: &Arc<SharedData>,
    message_id: serenity::MessageId,
    delivered: bool,
) -> bool {
    if delivered {
        return true;
    }
    let reason = ReactionControlReplyReason::QueueReactionFailed;
    let (correlation_id, semantic_event_id) =
        reaction_control_reply_delivery_ids(channel_id, message_id, reason);
    #[cfg(any(test, feature = "test-support"))]
    {
        let _ = (http, shared);
        TEST_REPLY_DELIVERIES.with(|deliveries| {
            deliveries
                .borrow_mut()
                .push((reason, correlation_id, semantic_event_id));
        });
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        if let Err(error) = super::serenity_reference::send_referenced_lifecycle_notice(
            http.clone(),
            shared.clone(),
            channel_id,
            message_id,
            "📬 큐에 추가됨 — 리액션 표시는 실패했지만 메시지는 큐잉되었습니다.",
            correlation_id,
            semantic_event_id,
        )
        .await
        {
            tracing::warn!(
                channel_id = channel_id.get(),
                message_id = message_id.get(),
                reason = reason.key(),
                error = %error,
                "[discord] reaction-control lifecycle notice delivery failed"
            )
        }
    }
    false
}

#[cfg(any(test, feature = "test-support"))]
pub fn take_test_reply_deliveries() -> Vec<ReactionControlReplyReason> {
    TEST_REPLY_DELIVERIES.with(|deliveries| {
        deliveries
            .borrow_mut()
            .drain(..)
            .map(|(reason, ..)| reason)
            .collect()
    })
}

pub fn reaction_control_reply_delivery_ids(
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
    reason: ReactionControlReplyReason,
) -> (String, String) {
    let correlation = format!(
        "intake-reaction-control:{}:{}",
        channel_id.get(),
        message_id.get()
    );
    let event = format!("{correlation}:{}", reason.key());
    (correlation, event)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        ReactionControlReplyReason, ensure_queue_reaction_or_fallback_http,
        take_test_reply_deliveries,
    };
    use poise::serenity_prelude::{ChannelId, MessageId};

    #[tokio::test(flavor = "current_thread")]
    async fn queue_reaction_delivery_uses_fallback_only_on_failure() {
        assert!(take_test_reply_deliveries().is_empty());
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(poise::serenity_prelude::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(455_400_000_000_301);
        let message_id = MessageId::new(455_400_000_000_302);

        assert!(
            ensure_queue_reaction_or_fallback_http(&http, channel_id, &shared, message_id, true,)
                .await
        );
        assert!(
            take_test_reply_deliveries().is_empty(),
            "successful queue reactions must remain reaction-only"
        );

        assert!(
            !ensure_queue_reaction_or_fallback_http(&http, channel_id, &shared, message_id, false,)
                .await
        );
        let replies = super::TEST_REPLY_DELIVERIES.with(std::cell::RefCell::take);
        let [(reason, correlation, event)] = replies.as_slice() else {
            panic!("expected a single queue fallback");
        };
        assert_eq!(*reason, ReactionControlReplyReason::QueueReactionFailed);
        assert_eq!(
            correlation,
            "intake-reaction-control:455400000000301:455400000000302"
        );
        assert_eq!(event, &format!("{correlation}:queue_reaction_failed"));
        assert!(
            !ensure_queue_reaction_or_fallback_http(&http, channel_id, &shared, message_id, false)
                .await
        );
        assert_eq!(
            super::TEST_REPLY_DELIVERIES.with(std::cell::RefCell::take),
            replies
        );
        let (other, event) = super::reaction_control_reply_delivery_ids(
            channel_id,
            message_id,
            ReactionControlReplyReason::QueuedCardPostFailed,
        );
        assert_eq!(&other, correlation);
        assert_eq!(event, format!("{correlation}:queued_card_post_failed"));
    }
}

use std::sync::Arc;

use poise::serenity_prelude as serenity;

use crate::services::discord::SharedData;

#[derive(Debug, PartialEq, Eq)]
struct Reply {
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
    content: String,
    reason: ReactionControlReplyReason,
    correlation_id: String,
    semantic_event_id: String,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_REPLY_DELIVERIES: std::cell::RefCell<Vec<Reply>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(any(test, feature = "test-support"))]
fn record_reply(reply: Reply) -> Result<(), String> {
    TEST_REPLY_DELIVERIES.with(|deliveries| deliveries.borrow_mut().push(reply));
    Ok(())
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
    if !delivered {
        send_reaction_control_reply_http(
            http,
            channel_id,
            shared,
            message_id,
            ReactionControlReplyReason::QueueReactionFailed,
            "📬 큐에 추가됨 — 리액션 표시는 실패했지만 메시지는 큐잉되었습니다.",
        )
        .await;
    }
    delivered
}

pub async fn send_reaction_control_reply(
    ctx: &serenity::Context,
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
    reason: ReactionControlReplyReason,
    content: &str,
) {
    send_reaction_control_reply_http(&ctx.http, channel_id, shared, message_id, reason, content)
        .await;
}

pub(in crate::services::discord) async fn send_reaction_control_reply_http(
    http: &Arc<serenity::http::Http>,
    channel_id: serenity::ChannelId,
    shared: &Arc<SharedData>,
    message_id: serenity::MessageId,
    reason: ReactionControlReplyReason,
    content: &str,
) {
    let (correlation_id, semantic_event_id) =
        reaction_control_reply_delivery_ids(channel_id, message_id, reason);
    deliver_reply(
        http,
        shared,
        Reply {
            channel_id,
            message_id,
            content: content.to_owned(),
            reason,
            correlation_id,
            semantic_event_id,
        },
        #[cfg(any(test, feature = "test-support"))]
        Some(record_reply),
    )
    .await;
}

async fn deliver_reply(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    reply: Reply,
    #[cfg(any(test, feature = "test-support"))] record: Option<fn(Reply) -> Result<(), String>>,
) {
    let (channel_id, message_id, reason) = (reply.channel_id, reply.message_id, reply.reason);
    let result = async {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(record) = record {
            return record(reply);
        }
        super::serenity_reference::send_referenced_lifecycle_notice(
            http.clone(),
            shared.clone(),
            reply.channel_id,
            reply.message_id,
            &reply.content,
            reply.correlation_id,
            reply.semantic_event_id,
        )
        .await
        .map(|_| ())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(
            channel_id = channel_id.get(),
            message_id = message_id.get(),
            reason = reason.key(),
            error = %error,
            "[discord] reaction-control lifecycle notice delivery failed"
        )
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn take_test_reply_deliveries() -> Vec<ReactionControlReplyReason> {
    TEST_REPLY_DELIVERIES.with(|deliveries| {
        deliveries
            .borrow_mut()
            .drain(..)
            .map(|reply| reply.reason)
            .collect()
    })
}

pub fn reaction_control_reply_delivery_ids(
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
    reason: ReactionControlReplyReason,
) -> (String, String) {
    (
        format!(
            "intake-reaction-control:{}:{}",
            channel_id.get(),
            message_id.get()
        ),
        format!(
            "intake-reaction-control:{}:{}:{}",
            channel_id.get(),
            message_id.get(),
            reason.key()
        ),
    )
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
        let take_one = || {
            super::TEST_REPLY_DELIVERIES.with(|slot| {
                let [reply]: [super::Reply; 1] = slot.take().try_into().unwrap();
                reply
            })
        };
        let first = take_one();
        assert_eq!(
            (first.channel_id, first.message_id),
            (channel_id, message_id)
        );
        assert_eq!(
            first.reason,
            ReactionControlReplyReason::QueueReactionFailed
        );
        assert_eq!(
            first.content,
            "📬 큐에 추가됨 — 리액션 표시는 실패했지만 메시지는 큐잉되었습니다."
        );
        assert_eq!(
            first.correlation_id,
            "intake-reaction-control:455400000000301:455400000000302"
        );
        assert_eq!(
            first.semantic_event_id,
            format!("{}:queue_reaction_failed", first.correlation_id)
        );
        assert!(
            !ensure_queue_reaction_or_fallback_http(&http, channel_id, &shared, message_id, false)
                .await
        );
        assert_eq!(take_one(), first);
        super::send_reaction_control_reply_http(
            &http,
            channel_id,
            &shared,
            message_id,
            ReactionControlReplyReason::QueuedCardPostFailed,
            &first.content,
        )
        .await;
        let other = take_one();
        assert_eq!(other.correlation_id, first.correlation_id);
        assert_eq!(
            other.semantic_event_id,
            format!("{}:queued_card_post_failed", first.correlation_id)
        );
        super::deliver_reply(
            &http,
            &shared,
            other,
            Some(|reply| {
                super::record_reply(reply)?;
                Err("injected failure".into())
            }),
        )
        .await;
        assert_eq!(
            take_test_reply_deliveries(),
            vec![ReactionControlReplyReason::QueuedCardPostFailed]
        );
        assert!(take_test_reply_deliveries().is_empty());
    }
}

use std::sync::Arc;

use poise::serenity_prelude::MessageId;

use super::{ChannelMailboxHandle, ChannelMailboxMsg, DispatchLease, QueuePersistenceContext};

impl ChannelMailboxHandle {
    pub async fn abandon_pending_dispatch(
        &self,
        user_message_id: MessageId,
        persistence: QueuePersistenceContext,
    ) -> bool {
        self.request(|reply| ChannelMailboxMsg::AbandonPendingDispatch {
            user_message_id,
            dispatch_lease: None,
            persistence,
            consume_marker: true,
            require_unreserved: false,
            reply,
        })
        .await
        .unwrap_or(false)
    }

    pub async fn abandon_pending_dispatch_if_lease_matches(
        &self,
        user_message_id: MessageId,
        dispatch_lease: Arc<DispatchLease>,
        persistence: QueuePersistenceContext,
    ) -> bool {
        self.request(|reply| ChannelMailboxMsg::AbandonPendingDispatch {
            user_message_id,
            dispatch_lease: Some(dispatch_lease),
            persistence,
            consume_marker: true,
            require_unreserved: false,
            reply,
        })
        .await
        .unwrap_or(false)
    }

    pub async fn retire_refused_dispatch_marker(
        &self,
        user_message_id: MessageId,
        persistence: QueuePersistenceContext,
    ) -> bool {
        self.request(|reply| ChannelMailboxMsg::AbandonPendingDispatch {
            user_message_id,
            dispatch_lease: None,
            persistence,
            consume_marker: true,
            require_unreserved: true,
            reply,
        })
        .await
        .unwrap_or(false)
    }

    pub async fn clear_pending_dispatch_reservation(
        &self,
        user_message_id: MessageId,
        persistence: QueuePersistenceContext,
    ) -> bool {
        self.request(|reply| ChannelMailboxMsg::AbandonPendingDispatch {
            user_message_id,
            dispatch_lease: None,
            persistence,
            consume_marker: false,
            require_unreserved: false,
            reply,
        })
        .await
        .unwrap_or(false)
    }
}

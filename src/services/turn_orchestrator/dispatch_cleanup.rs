use std::sync::Arc;

use poise::serenity_prelude::MessageId;

use super::{ChannelMailboxHandle, ChannelMailboxMsg, DispatchLease, QueuePersistenceContext};

impl ChannelMailboxHandle {
    pub async fn abandon_pending_dispatch(
        &self,
        user_message_id: MessageId,
        persistence: QueuePersistenceContext,
    ) -> bool {
        self.release_dispatch(user_message_id, persistence, None, true, false)
            .await
    }

    pub async fn abandon_pending_dispatch_if_lease_matches(
        &self,
        user_message_id: MessageId,
        dispatch_lease: Arc<DispatchLease>,
        persistence: QueuePersistenceContext,
    ) -> bool {
        self.release_dispatch(
            user_message_id,
            persistence,
            Some(dispatch_lease),
            true,
            false,
        )
        .await
    }

    pub async fn retire_refused_dispatch_marker(
        &self,
        user_message_id: MessageId,
        persistence: QueuePersistenceContext,
    ) -> bool {
        self.release_dispatch(user_message_id, persistence, None, true, true)
            .await
    }

    pub async fn clear_pending_dispatch_reservation(
        &self,
        user_message_id: MessageId,
        persistence: QueuePersistenceContext,
    ) -> bool {
        self.release_dispatch(user_message_id, persistence, None, false, false)
            .await
    }

    async fn release_dispatch(
        &self,
        user_message_id: MessageId,
        persistence: QueuePersistenceContext,
        dispatch_lease: Option<Arc<DispatchLease>>,
        consume_marker: bool,
        require_unreserved: bool,
    ) -> bool {
        self.request(|reply| ChannelMailboxMsg::AbandonPendingDispatch {
            user_message_id,
            dispatch_lease,
            persistence,
            consume_marker,
            require_unreserved,
            reply,
        })
        .await
        .unwrap_or(false)
    }
}

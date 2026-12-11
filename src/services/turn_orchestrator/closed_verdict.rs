//! For these arms an empty answer reads as "nothing to do", so a [`VerdictReply`] lets callers tell
//! a purge-closed (or dead) actor's refusal apart and stop before any follow-up.

use std::{sync::Arc, time::Duration};

use poise::serenity_prelude::{ChannelId, MessageId};
use tokio::sync::oneshot;

use super::clear_channel::{ActivePolicy, ClearAttempt};
use super::{
    ChannelMailboxHandle, ChannelMailboxMsg, ClearChannelResult, HydratePendingQueueResult,
    Intervention, MailboxUnreachable, QueuePersistenceContext, TakeHeadCondition,
    TakeNextSoftResult,
};
use crate::services::provider::CancelToken;

/// Why the actor did not carry out a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailboxRefusal {
    /// A registry purge closed the actor; the registry serves the channel
    /// with a fresh one.
    Closed,
    /// The actor task is gone.
    Unreachable,
}

/// Reply of a verdict arm: `send` is its answer; only the closed gate refuses.
pub(super) struct VerdictReply<T>(oneshot::Sender<Result<T, MailboxRefusal>>);

impl<T> VerdictReply<T> {
    pub(super) fn send(self, value: T) -> Result<(), Result<T, MailboxRefusal>> {
        self.0.send(Ok(value))
    }

    /// The closed gate's answer; returns `arm` for its log line.
    pub(super) fn refuse(self, arm: &'static str) -> &'static str {
        let _ = self.0.send(Err(MailboxRefusal::Closed));
        arm
    }
}

impl ChannelMailboxHandle {
    async fn request_verdict<T>(
        &self,
        build: impl FnOnce(VerdictReply<T>) -> ChannelMailboxMsg,
    ) -> Result<T, MailboxRefusal> {
        match self.request(|reply| build(VerdictReply(reply))).await {
            Ok(value) => value,
            Err(MailboxUnreachable) => Err(MailboxRefusal::Unreachable),
        }
    }

    pub async fn clear_recovery_marker_or_refused(&self) -> Result<(), MailboxRefusal> {
        self.request_verdict(|reply| ChannelMailboxMsg::ClearRecoveryMarker { reply })
            .await
    }

    pub async fn take_soft_matching_or_refused(
        &self,
        persistence: QueuePersistenceContext,
        primary_message_id: Option<MessageId>,
        head_condition: TakeHeadCondition,
    ) -> Result<TakeNextSoftResult, MailboxRefusal> {
        self.request_verdict(|reply| ChannelMailboxMsg::TakeNextSoft {
            persistence,
            primary_message_id,
            head_condition,
            reply,
        })
        .await
    }

    pub async fn clear_or_refused(
        &self,
        persistence: QueuePersistenceContext,
    ) -> Result<ClearChannelResult, MailboxRefusal> {
        // Await outside the mailbox so terminal settlement can release the contended custody.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut actor = None;
        loop {
            let (result, retry_actor) = self
                .clear_with_policy(persistence.clone(), ActivePolicy::Release, actor)
                .await?;
            if let Some(expected) = retry_actor
                && tokio::time::Instant::now() < deadline
            {
                actor = Some(expected);
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            if result.persistence.failed.contains(&"native_input") {
                tracing::warn!(
                    native_busy = result.persistence.native_busy,
                    "clear could not admit native input control"
                );
            }
            return Ok(result);
        }
    }

    pub async fn discard_waiting_or_refused(
        &self,
        persistence: QueuePersistenceContext,
    ) -> Result<ClearChannelResult, MailboxRefusal> {
        self.clear_with_policy(persistence, ActivePolicy::Preserve, None)
            .await
            .map(|(result, _)| result)
    }

    async fn clear_with_policy(
        &self,
        persistence: QueuePersistenceContext,
        active: ActivePolicy,
        retry_actor: Option<Arc<CancelToken>>,
    ) -> Result<ClearAttempt, MailboxRefusal> {
        self.request_verdict(|reply| ChannelMailboxMsg::Clear {
            persistence,
            active,
            retry_actor,
            reply,
        })
        .await
    }

    pub async fn hydrate_pending_queue_from_disk_or_refused(
        &self,
        persistence: QueuePersistenceContext,
    ) -> Result<HydratePendingQueueResult, MailboxRefusal> {
        self.request_verdict(|reply| ChannelMailboxMsg::HydratePendingQueueFromDisk {
            persistence,
            reply,
        })
        .await
    }

    pub async fn merge_restored_queue_items_or_refused(
        &self,
        items: Vec<Intervention>,
        persistence: QueuePersistenceContext,
    ) -> Result<HydratePendingQueueResult, MailboxRefusal> {
        self.request_verdict(|reply| ChannelMailboxMsg::MergeRestoredQueueItems {
            items,
            persistence,
            reply,
        })
        .await
    }

    pub async fn merge_restored_dispatch_marker_or_refused(
        &self,
        marker: Intervention,
        restored_override: Option<ChannelId>,
        persistence: QueuePersistenceContext,
    ) -> Result<HydratePendingQueueResult, MailboxRefusal> {
        self.request_verdict(|reply| ChannelMailboxMsg::MergeRestoredDispatchMarker {
            marker,
            restored_override,
            persistence,
            reply,
        })
        .await
    }
}

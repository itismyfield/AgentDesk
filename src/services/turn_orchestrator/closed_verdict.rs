//! For these arms an empty answer reads as "nothing to do", so a [`VerdictReply`] lets callers tell
//! a purge-closed (or dead) actor's refusal apart and stop before any follow-up.

use tokio::sync::oneshot;

use super::clear_channel::ActivePolicy;
use super::{
    ChannelMailboxHandle, ChannelMailboxMsg, ClearChannelResult, MailboxUnreachable,
    QueuePersistenceContext,
};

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

    pub async fn clear_or_refused(
        &self,
        persistence: QueuePersistenceContext,
    ) -> Result<ClearChannelResult, MailboxRefusal> {
        self.clear_with_policy(persistence, ActivePolicy::Release)
            .await
    }

    pub async fn discard_waiting_or_refused(
        &self,
        persistence: QueuePersistenceContext,
    ) -> Result<ClearChannelResult, MailboxRefusal> {
        self.clear_with_policy(persistence, ActivePolicy::Preserve)
            .await
    }

    async fn clear_with_policy(
        &self,
        persistence: QueuePersistenceContext,
        active: ActivePolicy,
    ) -> Result<ClearChannelResult, MailboxRefusal> {
        self.request_verdict(|reply| ChannelMailboxMsg::Clear {
            persistence,
            active,
            reply,
        })
        .await
    }
}

use super::*;

#[cfg(unix)]
pub mod canary_workspace;
pub mod kickoff;

pub fn persistence_context(
    shared: &SharedData,
    provider: &ProviderKind,
    _: ChannelId,
) -> crate::services::turn_orchestrator::QueuePersistenceContext {
    shared.queue_persistence_context(provider)
}

#[derive(Clone, Debug, Default)]
pub struct MailboxEnqueueOutcome {
    pub enqueued: bool,
    pub merged: bool,
    pub refusal_reason: Option<crate::services::turn_orchestrator::EnqueueRefusalReason>,
    pub persistence_error: Option<String>,
    pub owner_pending: bool,
}

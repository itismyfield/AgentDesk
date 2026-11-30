//! #5242 — mailbox reply result types, moved verbatim out of a registered giant.

use poise::serenity_prelude::{ChannelId, MessageId};

use super::QueueExitEvent;

pub struct HasPendingSoftQueueResult {
    pub has_pending: bool,
    pub queue_exit_events: Vec<QueueExitEvent>,
    // Uniform queue-mutation persistence-result surface; no consumer yet.
    // See `FinishTurnResult`.
    #[allow(dead_code)]
    pub(crate) persistence_error: Option<String>,
}

#[derive(Default)]
pub struct TryStartTurnResult {
    pub started: bool,
    /// The recovery fence refused the claim's episode as already ended.
    pub refused_released_episode: bool,
    /// The active turn's absorbed ids; the claim's own only when `started`.
    pub absorbed_source_ids: Vec<MessageId>,
    pub queue_exit_events: Vec<QueueExitEvent>,
    pub persistence_error: Option<String>,
}

pub struct RestartDrainResult {
    pub(crate) queued_count: usize,
    pub persistence_error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct QueuePersistenceFailure {
    pub channel_id: ChannelId,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct RestartDrainAllResult {
    pub queued_count: usize,
    pub persistence_errors: Vec<QueuePersistenceFailure>,
}

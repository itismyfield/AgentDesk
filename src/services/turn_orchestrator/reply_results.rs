use crate::domain::ids::{ChannelId, MessageId};

use super::QueueExitEvent;

#[derive(Default)]
pub struct TryStartTurnResult {
    pub started: bool,
    pub refused_released_episode: bool,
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

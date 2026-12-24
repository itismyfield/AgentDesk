use poise::serenity_prelude::{ChannelId, MessageId};

#[derive(Clone, Debug)]
pub struct SourceMessageQueuedGeneration {
    pub message_id: MessageId,
    pub queued_generation: u64,
    pub enqueued_at_epoch_us: Option<u64>,
    /// Positive, per-source proof that this queued payload came from a
    /// genuine user instruction. Unmarked sources retain drop-on-exit.
    pub preserve_on_cancel: bool,
    pub verified_human: bool,
    /// The route a lost claim resolved; travels with the source through merges and restores.
    pub route: Option<QueuedRoute>,
    /// Original intake origin; queue replay retains each source independently.
    pub origin: Option<String>,
    pub origin_id: Option<String>,
}

impl SourceMessageQueuedGeneration {
    pub fn new(message_id: MessageId, queued_generation: u64) -> Self {
        Self {
            message_id,
            queued_generation,
            enqueued_at_epoch_us: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|since| u64::try_from(since.as_micros()).ok()),
            preserve_on_cancel: false,
            verified_human: false,
            route: None,
            origin: None,
            origin_id: None,
        }
    }

    pub fn user_instruction(message_id: MessageId, queued_generation: u64) -> Self {
        Self {
            preserve_on_cancel: true,
            ..Self::new(message_id, queued_generation)
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The persisted form of a source record.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingQueueSourceGeneration {
    pub message_id: u64,
    pub queued_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) enqueued_at_epoch_us: Option<u64>,
    #[serde(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub preserve_on_cancel: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub verified_human: bool,
    /// Files written before routes were kept read as `None`, and that item resolves again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<QueuedRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) origin_id: Option<String>,
}

/// Where a turn resolved to run and the routing its claim publishes, kept with a queued item so
/// a replay uses this decision instead of resolving again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QueuedRoute {
    pub target: ChannelId,
    pub parent: Option<ChannelId>,
    pub role: Option<ChannelId>,
}

#[cfg(test)]
#[path = "source_generation_origin_tests.rs"]
mod origin_tests;

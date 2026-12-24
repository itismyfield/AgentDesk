use poise::serenity_prelude::{ChannelId, MessageId, UserId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnKind {
    Foreground,
    BackgroundTrigger,
}

impl TurnKind {
    pub fn is_background_trigger(self) -> bool {
        matches!(self, TurnKind::BackgroundTrigger)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntakeExecution {
    Executed,
    Deferred,
    ConsumedProtected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntakeRequest {
    pub intake_outbox_id: Option<i64>,
    pub channel_id: ChannelId,
    pub user_msg_id: MessageId,
    pub source_message_ids: Vec<MessageId>,
    pub busy_followup_retry_user_msg_id: MessageId,
    pub request_owner: UserId,
    pub request_owner_name: String,
    pub user_text: String,
    pub reply_to_user_message: bool,
    pub defer_watcher_resume: bool,
    pub wait_for_completion: bool,
    pub merge_consecutive: bool,
    pub reply_context: Option<String>,
    pub has_reply_boundary: bool,
    pub dm_hint: Option<bool>,
    pub turn_kind: TurnKind,
    pub preserve_on_cancel: bool,
}

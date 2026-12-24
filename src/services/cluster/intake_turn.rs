use poise::serenity_prelude::{ChannelId, Message, MessageId, MessageType, UserId};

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IntakePromptOrigin {
    #[default]
    Unknown,
    DiscordHuman,
}

impl IntakePromptOrigin {
    pub fn from_discord_message(message: &Message) -> Self {
        if crate::services::tui_input::input_key::is_real_discord_message_id_value(message.id.get())
            && !message.author.bot
            && !message.author.system
            && message.webhook_id.is_none()
            && matches!(
                message.kind,
                MessageType::Regular | MessageType::InlineReply
            )
        {
            Self::DiscordHuman
        } else {
            Self::Unknown
        }
    }

    pub const fn verified_human(self) -> bool {
        matches!(self, Self::DiscordHuman)
    }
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
    pub prompt_origin: IntakePromptOrigin,
    pub preserve_on_cancel: bool,
}

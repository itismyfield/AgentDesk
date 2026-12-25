#[cfg(unix)]
use crate::domain::human_input::native_source::Episode;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::provider::ProviderKind;

#[derive(Clone, Debug)]
pub struct ExecutionContext {
    pub provider: ProviderKind,
    pub channel_id: u64,
    pub channel_name: Option<String>,
    pub agent_id: Option<String>,
    pub logical_channel_id: Option<u64>,
    pub thread_id: Option<u64>,
    pub thread_title: Option<String>,
    pub request_owner_user_id: u64,
    pub user_msg_id: u64,
    pub source_message_ids: Vec<u64>,
    pub input_origin_ids: Vec<String>,
    pub agy_imessage_source_sha256: Option<String>,
    pub intake_outbox_id: Option<i64>,
    pub busy_followup_retry_user_msg_id: u64,
    pub user_text: String,
    pub session_id: Option<String>,
    pub session_key: Option<String>,
    pub tmux_session_name: Option<String>,
    pub worktree_path: Option<String>,
    pub started_at: String,
    pub born_generation: u64,
    pub delivery_bot: Option<String>,
    pub silent_turn: bool,
    pub turn_nonce: Option<String>,
    pub followup_reply_context: Option<String>,
    pub followup_has_reply_boundary: bool,
    pub followup_merge_consecutive: bool,
    pub followup_pending_uploads: PendingUploads,
    pub followup_preserve_on_cancel: bool,
}

impl ExecutionContext {
    pub fn new(
        provider: ProviderKind,
        channel_id: u64,
        request_owner_user_id: u64,
        user_msg_id: u64,
        user_text: String,
    ) -> Self {
        Self {
            provider,
            channel_id,
            channel_name: None,
            agent_id: None,
            logical_channel_id: Some(channel_id),
            thread_id: None,
            thread_title: None,
            request_owner_user_id,
            user_msg_id,
            source_message_ids: Vec::new(),
            input_origin_ids: Vec::new(),
            agy_imessage_source_sha256: None,
            intake_outbox_id: None,
            busy_followup_retry_user_msg_id: user_msg_id,
            user_text,
            session_id: None,
            session_key: None,
            tmux_session_name: None,
            worktree_path: None,
            started_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            born_generation: crate::services::discord::runtime_store::process_generation(),
            delivery_bot: None,
            silent_turn: false,
            turn_nonce: Some(uuid::Uuid::new_v4().to_string()),
            followup_reply_context: None,
            followup_has_reply_boundary: false,
            followup_merge_consecutive: false,
            followup_pending_uploads: Vec::new(),
            followup_preserve_on_cancel: false,
        }
    }

    pub fn stored(&self) -> serde_json::Value {
        serde_json::json!({
            "session_key": self.session_key,
            "agent_id": self.agent_id,
            "channel_name": self.channel_name,
            "logical_channel_id": self.logical_channel_id,
            "thread_id": self.thread_id,
            "thread_title": self.thread_title,
            "worktree_path": self.worktree_path,
            "followup_reply_context": self.followup_reply_context,
            "started_at": self.started_at,
            "user_text": self.user_text,
            "input_origin_ids": self.input_origin_ids,
            "tmux_session_name": self.tmux_session_name,
            "request_owner_user_id": self.request_owner_user_id
        })
    }
}

#[cfg(unix)]
impl ExecutionContext {
    pub(super) fn of_claim(
        provider: &ProviderKind,
        claim: &crate::services::turn_orchestrator::native_settlement::EffectClaim,
    ) -> Result<Self, String> {
        use crate::services::turn_orchestrator::native_settlement::Disposition;
        let episode = claim.episode().ok_or("missing native episode")?;
        claim
            .target()
            .execution()
            .ok_or("native execution missing")?;
        if !episode.extra.contains_key("execution")
            && claim.outcome().disposition == Disposition::Cancelled
        {
            let mut turn = Self::named(provider, claim.channel(), episode);
            turn.started_at = claim.capture().confirmed_at.to_rfc3339();
            return Ok(turn);
        }
        Self::of_episode(provider, claim.channel(), episode)
    }

    fn named(provider: &ProviderKind, channel: u64, episode: &Episode) -> Self {
        let message = episode.user_message_id;
        let mut turn = Self::new(provider.clone(), channel, 0, message, String::new());
        turn.born_generation = episode.generation;
        turn.turn_nonce = Some(episode.turn_nonce.clone());
        turn
    }

    pub(super) fn of_episode(
        provider: &ProviderKind,
        channel: u64,
        episode: &Episode,
    ) -> Result<Self, String> {
        let mut turn = Self::named(provider, channel, episode);
        let stored = &(episode.extra.get("execution")).ok_or("missing native context")?;
        turn.request_owner_user_id = field(stored, "request_owner_user_id")?;
        turn.user_text = field(stored, "user_text")?;
        turn.session_key = field(stored, "session_key")?;
        turn.agent_id = field(stored, "agent_id")?;
        turn.channel_name = field(stored, "channel_name")?;
        turn.logical_channel_id = field(stored, "logical_channel_id")?;
        turn.thread_id = field(stored, "thread_id")?;
        turn.thread_title = field(stored, "thread_title")?;
        turn.worktree_path = field(stored, "worktree_path")?;
        turn.followup_reply_context = field(stored, "followup_reply_context")?;
        turn.started_at = field(stored, "started_at")?;
        turn.input_origin_ids = field(stored, "input_origin_ids")?;
        turn.tmux_session_name = field(stored, "tmux_session_name")?;
        Ok(turn)
    }
}

#[cfg(unix)]
fn field<T: serde::de::DeserializeOwned>(
    stored: &serde_json::Value,
    name: &str,
) -> Result<T, String> {
    serde_json::from_value(stored[name].clone()).map_err(|error| format!("{name}: {error}"))
}

use super::{ChannelId, DEFAULT_ALLOWED_TOOLS, Instant, ProviderKind, UserId};

#[derive(Clone)]
pub struct DiscordBotSettings {
    pub agent: Option<String>,
    pub provider: ProviderKind,
    pub allowed_tools: Vec<String>,
    pub allowed_channel_ids: Vec<u64>,
    pub require_mention_channel_ids: Vec<u64>,
    pub channel_model_overrides: std::collections::HashMap<String, String>,
    pub channel_fast_modes: std::collections::HashMap<String, bool>,
    pub channel_fast_mode_reset_pending: std::collections::HashSet<String>,
    pub channel_relaunch_pending: std::collections::HashSet<String>,
    pub channel_effort_levels: std::collections::HashMap<String, String>,
    pub owner_user_id: Option<u64>,
    pub allowed_user_ids: Vec<u64>,
    pub allow_all_users: bool,
    pub allowed_bot_ids: Vec<u64>,
}

impl Default for DiscordBotSettings {
    fn default() -> Self {
        Self {
            agent: None,
            provider: ProviderKind::Claude,
            allowed_tools: DEFAULT_ALLOWED_TOOLS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            allowed_channel_ids: Vec::new(),
            require_mention_channel_ids: Vec::new(),
            channel_model_overrides: std::collections::HashMap::new(),
            channel_fast_modes: std::collections::HashMap::new(),
            channel_fast_mode_reset_pending: std::collections::HashSet::new(),
            channel_relaunch_pending: std::collections::HashSet::new(),
            channel_effort_levels: std::collections::HashMap::new(),
            owner_user_id: None,
            allowed_user_ids: Vec::new(),
            allow_all_users: false,
            allowed_bot_ids: Vec::new(),
        }
    }
}

impl DiscordBotSettings {
    pub fn allows_human_input(&self, author_id: u64) -> bool {
        author_id != 0
            && self.owner_user_id.is_some()
            && (self.owner_user_id == Some(author_id) || self.allowed_user_ids.contains(&author_id))
    }
}

#[derive(Clone)]
pub struct ModelPickerPendingState {
    pub owner_user_id: UserId,
    pub target_channel_id: ChannelId,
    pub pending_model: Option<String>,
    pub updated_at: Instant,
}

pub const CHANNEL_ROSTER_MAX_USERS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    pub(in crate::services) id: UserId,
    pub(in crate::services) name: String,
}

impl UserRecord {
    pub(in crate::services) fn new(id: UserId, name: &str) -> Self {
        let collapsed = name.split_whitespace().collect::<Vec<_>>().join(" ");
        let base = if collapsed.is_empty() {
            format!("user {}", id.get())
        } else {
            collapsed
        };
        let sanitized = base
            .chars()
            .map(|ch| match ch {
                '\r' | '\n' => ' ',
                _ => ch,
            })
            .collect::<String>();
        Self {
            id,
            name: sanitized.split_whitespace().collect::<Vec<_>>().join(" "),
        }
    }

    pub(in crate::services) fn label(&self) -> String {
        format!("{} (ID: {})", self.name, self.id.get())
    }
}

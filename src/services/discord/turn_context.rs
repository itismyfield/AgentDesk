use super::gateway::TurnGateway;
use super::{Arc, ChannelId, InflightTurnState, MessageId, ProviderKind, RoleBinding};
use crate::services::memory::TokenUsage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatcherHandoffClaimOutcome {
    None,
    ReusedExisting,
    Spawned,
}

pub(super) const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub(super) const LIVE_LONG_RUN_HEARTBEAT_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeCompletionSignal {
    Finalized,
    DeferredToCustody,
    DeferredToOwner,
    Unresolved,
    EntryAborted,
}

pub struct TurnBridgeContext {
    pub provider: ProviderKind,
    pub gateway: Arc<dyn TurnGateway>,
    pub channel_id: ChannelId,
    pub user_msg_id: Option<MessageId>,
    pub user_text_owned: String,
    pub request_owner_name: String,
    pub role_binding: Option<RoleBinding>,
    pub adk_session_key: Option<String>,
    pub adk_session_name: Option<String>,
    pub adk_session_info: Option<String>,
    pub adk_cwd: Option<String>,
    pub dispatch_id: Option<String>,
    pub dispatch_kind: Option<String>,
    pub memory_recall_usage: TokenUsage,
    pub context_window_tokens: u64,
    pub context_compact_percent: u64,
    pub current_msg_id: Option<MessageId>,
    pub response_sent_offset: usize,
    pub full_response: String,
    pub tmux_last_offset: Option<u64>,
    pub new_session_id: Option<String>,
    pub defer_watcher_resume: bool,
    pub reuse_status_panel_message: bool,
    pub completion_tx: Option<tokio::sync::oneshot::Sender<BridgeCompletionSignal>>,
    pub is_external_input_tui_direct: bool,
    pub inflight_state: InflightTurnState,
}

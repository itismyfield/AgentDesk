//! State carried by the watcher collector, including cooperative continuation.
use super::*;

#[allow(clippy::large_enum_variant)]
pub enum CollectOutcome {
    ContinueWatcherLoop,
    Fallthrough(CollectedTurnStream),
}

pub struct TurnStreamCollectorContext {
    pub http: Arc<serenity::Http>,
    pub shared: Arc<SharedData>,
    pub channel_id: ChannelId,
    pub watcher_provider: ProviderKind,
    pub tmux_session_name: String,
    pub output_path: String,
    pub input_fifo_path: String,
    pub watcher_thread_channel_id: Option<u64>,
    pub cancel: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    pub pause_epoch: Arc<AtomicU64>,
    pub turn_delivered: Arc<AtomicBool>,
    pub last_heartbeat_ts_ms: Arc<AtomicI64>,
    pub jsonl_notify: Arc<tokio::sync::Notify>,
    pub dead_marker_notify: Arc<tokio::sync::Notify>,
    pub turn_result_relayed: bool,
    pub restored_injected_prompt_message_id: Option<u64>,
    pub host: Arc<HostSnapshot>,
    pub watcher_instance_id: u64,
}

pub struct TurnStreamCollectorIo {
    pub data: Vec<u8>,
    pub data_start_offset: u64,
    pub epoch_snapshot: u64,
    pub source_authority: WatcherSourceAuthority,
}

pub struct TurnParseState<'a> {
    pub retained_source: &'a Option<Arc<std::fs::File>>,
    pub continuation: &'a mut Option<CollectedTurnStream>,
    pub current_offset: &'a mut u64,
    pub all_data: &'a mut String,
    pub all_data_start_offset: &'a mut u64,
    pub utf8_decoder: &'a mut Utf8ChunkDecoder,
    pub pending_terminal_rewind_seed: &'a mut Option<RestoredWatcherTurn>,
    pub restored_turn: &'a mut Option<RestoredWatcherTurn>,
    pub terminal_rewind_attempt_key: &'a mut Option<WatcherRewindAttemptKey>,
    pub terminal_rewind_attempts: &'a mut u8,
    pub watcher_turn_nonce: &'a Option<String>,
    pub watcher_turn_identity: &'a Option<crate::services::discord::inflight::InflightTurnIdentity>,
    pub last_activity_heartbeat_at: &'a mut Option<std::time::Instant>,
    pub active_stream_inflight_reacquire_logged: &'a mut bool,
}

#[cfg(any(test, feature = "test-support"))]
impl TurnParseState<'_> {
    pub fn has_pending_utf8(&self) -> bool {
        self.utf8_decoder.has_pending()
    }
}

pub struct SupervisorRelayState<'a> {
    pub producer_registry: &'a Arc<RelayProducerRegistry>,
    pub cached_relay_producer: &'a mut Option<RelayProducer>,
    pub all_data_fully_mirrored_to_session_relay: &'a mut bool,
    pub all_data_session_bound_relay_ack: &'a mut Option<SessionBoundRelayAckTarget>,
    pub all_data_first_forwarded_relay_sequence: &'a mut Option<u64>,
}

#[derive(Default)]
pub struct MonitorAutoTurnState {
    pub(in crate::services::discord) monitor_auto_turn_claimed: bool,
    pub(in crate::services::discord) monitor_auto_turn_deferred: bool,
    pub(in crate::services::discord) monitor_auto_turn_finished: bool,
    pub(in crate::services::discord) monitor_auto_turn_synthetic_msg_id: Option<MessageId>,
    pub(in crate::services::discord) monitor_auto_turn_ledger_generation: Option<u64>,
}

#[derive(Default)]
pub struct RenderSeedState {
    pub(in crate::services::discord) placeholder_msg_id: Option<serenity::MessageId>,
    pub(in crate::services::discord) placeholder_from_restored_inflight: bool,
    pub(in crate::services::discord) status_panel_msg_id: Option<serenity::MessageId>,
    pub(in crate::services::discord) last_status_panel_text: String,
    pub(in crate::services::discord) last_edit_text: String,
    pub(in crate::services::discord) response_sent_offset: usize,
    pub(in crate::services::discord) watcher_streaming_rollover_frozen_msg_ids:
        Vec<serenity::MessageId>,
    pub(in crate::services::discord::tmux::tmux_watcher) completion_footer_terminal_target:
        Option<WatcherCompletionFooterTerminalTarget>,
}

#[derive(Clone)]
pub struct ActiveReadState {
    pub last_output_at: tokio::time::Instant,
    pub(in crate::services::discord::tmux::tmux_watcher) tmux_death_observed: bool,
    pub(in crate::services::discord::tmux::tmux_watcher) ready_for_input_failure_notice:
        Option<String>,
    pub(in crate::services::discord::tmux::tmux_watcher) ready_for_input_stall_dispatch_id:
        Option<String>,
    pub(in crate::services::discord::tmux::tmux_watcher) ready_for_input_stall_inflight_snapshot:
        Option<InflightTurnState>,
    pub(in crate::services::discord::tmux::tmux_watcher) fresh_ready_for_input_idle: bool,
}

/// A body restored from an inflight row, with the producer read that wrote it when known.
#[derive(Clone, Debug, Default)]
pub struct RestoredResponseSeed {
    pub(in crate::services::discord) body: String,
    pub(in crate::services::discord) source: Option<SeedBodySource>,
    /// Turn of the restored row that started this collection; kept even while `body` is empty.
    pub(in crate::services::discord) producer_turn_nonce: Option<String>,
}

#[derive(Clone)]
pub struct CollectedTurnStream {
    pub turn_data_start_offset: u64,
    pub(in crate::services::discord::tmux::tmux_watcher) suppress_tui_body: bool,
    pub(in crate::services::discord::tmux::tmux_watcher) source_authority: WatcherSourceAuthority,
    pub(in crate::services::discord::tmux::tmux_watcher) mixed_read_provenance: bool,
    pub split_trailing_turn_follows: bool,
    pub(in crate::services::discord::tmux::tmux_watcher) state: StreamLineState,
    pub restored_response_seed: RestoredResponseSeed,
    pub full_response: String,
    pub tool_state: WatcherToolState,
    pub placeholder_msg_id: Option<serenity::MessageId>,
    pub placeholder_from_restored_inflight: bool,
    pub status_panel_msg_id: Option<serenity::MessageId>,
    pub(in crate::services::discord::tmux::tmux_watcher) single_message_panel_footer_mode: bool,
    pub startup_inflight_snapshot: Option<InflightTurnState>,
    pub completion_actor: Option<std::sync::Weak<crate::services::provider::CancelToken>>,
    pub(in crate::services::discord::tmux::tmux_watcher) summary_actor:
        Option<std::sync::Weak<crate::services::provider::CancelToken>>,
    // #3805 P2 (PR-C): this turn's status-panel generation epoch, SEEDED from
    // the on-disk row so a restart re-hydrating an existing panel carries the
    // SAME epoch it was created with (a stale-epoch completion is thus never
    // falsely skipped). The two-message create bumps it (opens the epoch on a
    // fresh bind); the completion guard proves it against the on-disk epoch.
    // Inert on the default-OFF path (stays 0) and while no mid-turn re-anchor
    // exists yet (PR-D) — this turn's epoch always equals the on-disk epoch.
    pub(in crate::services::discord::tmux::tmux_watcher) this_turn_status_panel_generation: u64,
    pub(in crate::services::discord::tmux::tmux_watcher) turn_is_external_input_for_session: bool,
    pub(in crate::services::discord::tmux::tmux_watcher) turn_identity_for_panel:
        Option<crate::services::discord::inflight::InflightTurnIdentity>,
    pub(in crate::services::discord::tmux::tmux_watcher) status_panel_started_at: i64,
    pub(in crate::services::discord::tmux::tmux_watcher) last_status_panel_text: String,
    pub last_edit_text: String,
    pub response_sent_offset: usize,
    pub watcher_streaming_rollover_frozen_msg_ids: Vec<serenity::MessageId>,
    pub(in crate::services::discord::tmux::tmux_watcher) finish_mailbox_on_completion: bool,
    pub monitor_auto_turn_claimed: bool,
    pub monitor_auto_turn_deferred: bool,
    pub monitor_auto_turn_finished: bool,
    pub monitor_auto_turn_synthetic_msg_id: Option<MessageId>,
    pub monitor_auto_turn_ledger_generation: Option<u64>,
    pub(in crate::services::discord::tmux::tmux_watcher) completion_footer_terminal_target:
        Option<WatcherCompletionFooterTerminalTarget>,
    pub session_bound_relay_turn_fully_mirrored: bool,
    pub session_bound_relay_turn_first_forwarded_sequence: Option<u64>,
    pub found_result: bool,
    pub terminal_kind: Option<WatcherTerminalKind>,
    pub(in crate::services::discord::tmux::tmux_watcher) terminal_evidence_offset: Option<u64>,
    pub(in crate::services::discord::tmux::tmux_watcher) is_prompt_too_long: bool,
    pub stale_resume_detected: bool,
    pub task_notification_kind: Option<TaskNotificationKind>,
    pub(in crate::services::discord::tmux::tmux_watcher) task_notification_context:
        Option<crate::services::discord::task_notification_delivery::TaskNotificationContext>,
    pub assistant_text_seen: bool,
    pub fresh_assistant_text_seen: bool,
    pub(in crate::services::discord::tmux::tmux_watcher) was_paused: bool,
    pub active_read_state: Option<ActiveReadState>,
    pub(in crate::services::discord::tmux::tmux_watcher) soft_terminal_seen_at:
        Option<tokio::time::Instant>,
    pub(in crate::services::discord::tmux::tmux_watcher) auto_compaction_lifecycle_attempted: bool,
    pub(in crate::services::discord::tmux::tmux_watcher) monitor_auto_turn_preamble_injected: bool,
}

impl TurnStreamCollectorContext {
    pub(in crate::services::discord::tmux::tmux_watcher) fn from_poll(
        context: &PollWatcherContext<'_>,
        controls: &PollWatcherControls<'_>,
        input_fifo_path: &str,
        turn_result_relayed: bool,
        restored_injected_prompt_message_id: Option<u64>,
    ) -> Self {
        Self {
            http: context.http.clone(),
            shared: context.shared.clone(),
            channel_id: context.channel_id,
            watcher_provider: context.watcher_provider.clone(),
            tmux_session_name: context.tmux_session_name.into(),
            output_path: context.output_path.into(),
            input_fifo_path: input_fifo_path.into(),
            watcher_thread_channel_id: context.watcher_thread_channel_id,
            cancel: controls.cancel.clone(),
            paused: controls.paused.clone(),
            pause_epoch: controls.pause_epoch.clone(),
            turn_delivered: controls.turn_delivered.clone(),
            last_heartbeat_ts_ms: controls.last_heartbeat_ts_ms.clone(),
            jsonl_notify: controls.jsonl_notify.clone(),
            dead_marker_notify: controls.dead_marker_notify.clone(),
            turn_result_relayed,
            restored_injected_prompt_message_id,
            host: context.host.clone(),
            watcher_instance_id: context.watcher_instance_id,
        }
    }
}

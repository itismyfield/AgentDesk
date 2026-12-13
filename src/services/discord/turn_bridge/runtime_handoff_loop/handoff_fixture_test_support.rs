use super::*;
use crate::services::discord::inflight::GuardedSaveOutcome;

pub struct HandoffObservation {
    pub outcome: Option<GuardedSaveOutcome>,
    pub retry_message: Option<RuntimeHandoffLoopMessage>,
    pub terminal_control_ready_observed: bool,
    pub tmux_last_offset: Option<u64>,
    pub watcher_owner_channel_id: ChannelId,
    pub terminal_control_drain_until: Option<std::time::Instant>,
    pub watcher_slots: usize,
}

pub async fn dispatch_process_handoff(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &mut InflightTurnState,
    message: RuntimeHandoffLoopMessage,
    state_dirty: &mut bool,
    done: bool,
) -> HandoffObservation {
    let channel_id = ChannelId::new(state.channel_id);
    let mut terminal_control_ready_observed = false;
    let mut tmux_last_offset = None;
    let mut watcher_owner_channel_id = channel_id;
    let mut terminal_control_drain_until = done.then(|| {
        std::time::Instant::now()
            .checked_add(std::time::Duration::from_secs(60))
            .expect("terminal drain deadline")
    });
    let mut last_activity_heartbeat_at = None;
    let actor_nonce = state.turn_nonce.clone();

    let outcome = handle_runtime_handoff_loop_message(
        message,
        RuntimeHandoffLoopContext {
            shared_owned: shared,
            provider,
            channel_id,
            done,
            adk_session_name: &None,
            captured_nonce: actor_nonce.as_deref(),
        },
        RuntimeHandoffLoopState {
            terminal_control_ready_observed: &mut terminal_control_ready_observed,
            tmux_last_offset: &mut tmux_last_offset,
            inflight_state: state,
            watcher_owner_channel_id: &mut watcher_owner_channel_id,
            state_dirty,
            terminal_control_drain_until: &mut terminal_control_drain_until,
            last_activity_heartbeat_at: &mut last_activity_heartbeat_at,
        },
    )
    .await;
    HandoffObservation {
        outcome: outcome.guarded_save_outcome,
        retry_message: outcome.retry_message,
        terminal_control_ready_observed,
        tmux_last_offset,
        watcher_owner_channel_id,
        terminal_control_drain_until,
        watcher_slots: shared.tmux_watchers.len(),
    }
}

pub fn runtime_seed(provider: ProviderKind, channel_id: u64) -> InflightTurnState {
    InflightTurnState::new(
        provider,
        channel_id,
        Some("adk-4259-r2".to_string()),
        42_001,
        77_010,
        18,
        "runtime handoff".to_string(),
        Some("provider-session-before-handoff".to_string()),
        None,
        Some("/seeded/runtime-output.jsonl".to_string()),
        None,
        512,
    )
}

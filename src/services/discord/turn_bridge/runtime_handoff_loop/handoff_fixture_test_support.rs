use super::*;
use crate::services::discord::inflight::GuardedSaveOutcome;

pub struct HandoffObservation {
    pub outcome: Option<GuardedSaveOutcome>,
    pub retry_message: Option<RuntimeHandoffLoopMessage>,
    pub terminal_control_ready_observed: bool,
    pub(super) tmux_last_offset: Option<u64>,
    pub watcher_owner_channel_id: ChannelId,
    pub(super) terminal_control_drain_until: Option<std::time::Instant>,
    pub claim_outcome: WatcherHandoffClaimOutcome,
    pub tmux_handed_off: bool,
    pub watcher_relay_available: bool,
    pub watcher_delivery_pin: Option<WatcherClaimIncarnation>,
    pub watcher_slots: usize,
    pub(super) adopted_after_done: bool,
}

pub(super) async fn dispatch_process_handoff_with_pin(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &mut InflightTurnState,
    message: RuntimeHandoffLoopMessage,
    state_dirty: &mut bool,
    done: bool,
    initial_watcher_delivery_pin: Option<WatcherClaimIncarnation>,
) -> HandoffObservation {
    let channel_id = ChannelId::new(state.channel_id);
    let mut terminal_control_ready_observed = false;
    let mut tmux_last_offset = initial_watcher_delivery_pin
        .as_ref()
        .map(|_| state.last_offset);
    let mut watcher_owner_channel_id = channel_id;
    let mut standby_relay_owns_output = false;
    let mut watcher_relay_available_for_turn = false;
    let mut watcher_delivery_pin = initial_watcher_delivery_pin;
    let mut watcher_handoff_claim_outcome = WatcherHandoffClaimOutcome::None;
    let mut tmux_handed_off = false;
    let mut watcher_owns_assistant_relay = false;
    let mut terminal_control_drain_until = done.then(|| {
        std::time::Instant::now()
            .checked_add(std::time::Duration::from_secs(60))
            .expect("terminal drain deadline")
    });
    let mut last_activity_heartbeat_at = None;
    let mut watcher_adopted_after_done = false;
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
            standby_relay_owns_output: &mut standby_relay_owns_output,
            watcher_relay_available_for_turn: &mut watcher_relay_available_for_turn,
            watcher_delivery_pin: &mut watcher_delivery_pin,
            watcher_handoff_claim_outcome: &mut watcher_handoff_claim_outcome,
            tmux_handed_off: &mut tmux_handed_off,
            watcher_owns_assistant_relay: &mut watcher_owns_assistant_relay,
            watcher_adopted_after_done: &mut watcher_adopted_after_done,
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
        claim_outcome: watcher_handoff_claim_outcome,
        tmux_handed_off,
        watcher_relay_available: watcher_relay_available_for_turn,
        watcher_delivery_pin,
        watcher_slots: shared.tmux_watchers.len(),
        adopted_after_done: watcher_adopted_after_done,
    }
}

pub async fn dispatch_process_handoff(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &mut InflightTurnState,
    message: RuntimeHandoffLoopMessage,
    state_dirty: &mut bool,
    done: bool,
) -> HandoffObservation {
    dispatch_process_handoff_with_pin(shared, provider, state, message, state_dirty, done, None)
        .await
}

pub fn runtime_seed(provider: ProviderKind, channel_id: u64) -> InflightTurnState {
    InflightTurnState::new(
        provider,
        channel_id,
        Some("adk-4259-r2".to_string()),
        343_742_347_365_974_026,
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

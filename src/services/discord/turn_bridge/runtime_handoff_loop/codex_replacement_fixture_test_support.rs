use super::handoff_fixture_test_support::dispatch_process_handoff;
use super::*;
use crate::services::discord::inflight::{GuardedSaveOutcome, load_inflight_state};
use crate::services::discord::shared_state::test_rest;
use std::sync::atomic::AtomicBool;

/// The actual RuntimeReady dispatch, using the fixture REST client and gateway seam. It stamps
/// the replacement row and leaves the paused incumbent untouched; no successor watcher starts.
pub async fn stamp_codex_replacement_for_test(
    shared: &Arc<SharedData>,
    state: &mut InflightTurnState,
    handoff: RuntimeHandoff,
    incumbent_cancel: &Arc<AtomicBool>,
    http: Arc<serenity::Http>,
) {
    let channel = ChannelId::new(state.channel_id);
    let RuntimeHandoff::CodexTui {
        ref rollout_path, ..
    } = handoff
    else {
        panic!("fixture must use the actual Codex RuntimeReady frame");
    };
    let output = rollout_path.clone();
    let before = load_inflight_state(&ProviderKind::Codex, state.channel_id)
        .expect("same managed row exists before RuntimeReady");
    assert_eq!(before.user_msg_id, state.user_msg_id);
    assert_eq!(before.turn_nonce, state.turn_nonce);

    let _rest = test_rest::install(http);
    let _gateway = super::test_gateway::connect();
    let mut dirty = false;
    let observed = dispatch_process_handoff(
        shared,
        &ProviderKind::Codex,
        state,
        RuntimeHandoffLoopMessage::RuntimeReady { handoff },
        &mut dirty,
        false,
    )
    .await;
    assert_eq!(observed.outcome, Some(GuardedSaveOutcome::Saved));
    assert!(observed.retry_message.is_none());
    assert_eq!(observed.claim_outcome, WatcherHandoffClaimOutcome::None);
    assert!(observed.terminal_control_ready_observed);
    assert!(!observed.tmux_handed_off && !observed.watcher_relay_available);
    assert!(observed.watcher_delivery_pin.is_none());
    let incumbent = shared
        .tmux_watchers
        .get(&channel)
        .expect("paused incumbent stays registered");
    assert!(Arc::ptr_eq(&incumbent.cancel, incumbent_cancel));
    assert!(!incumbent_cancel.load(Ordering::Acquire));
    drop(incumbent);
    let after = load_inflight_state(&ProviderKind::Codex, state.channel_id)
        .expect("runtime stamp preserved the managed turn");
    assert_eq!(after.user_msg_id, before.user_msg_id);
    assert_eq!(after.turn_nonce, before.turn_nonce);
    assert_eq!(after.runtime_kind, Some(RuntimeHandoffKind::CodexTui));
    assert_eq!(after.output_path.as_deref(), Some(output.as_str()));
}

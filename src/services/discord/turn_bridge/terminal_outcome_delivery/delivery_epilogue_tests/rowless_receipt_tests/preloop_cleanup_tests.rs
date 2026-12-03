//! Start before the post-loop controller, not at the later receipt gate.

use super::*;
use crate::services::discord::{
    abandon_request_store,
    formatting::{LongRunningCloseTrigger, MonitorHandoffReason},
    placeholder_controller::{PlaceholderActiveInput, PlaceholderKey},
    turn_bridge::{guards::InflightCleanupGuard, post_loop_finalize::*},
};

#[tokio::test]
async fn aborted_delivery_future_preserves_same_user_and_zero_id_successor_5071() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    for user_msg_id in [DRIVER_USER_MSG_ID, 0] {
        let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
        let (mut ctx, mut state) = driver.parts();
        ctx.user_msg_id = None;
        state.inflight_state.user_msg_id = user_msg_id;
        state.inflight_state.turn_nonce = Some("captured-actor".into());
        inflight::save_inflight_state(&state.inflight_state).unwrap();
        let mut successor = state.inflight_state.clone();
        successor.turn_nonce = Some("successor-actor".into());
        successor.long_running_placeholder_active = true;
        let guard = InflightCleanupGuard::for_completion_test(
            &state.inflight_state,
            driver.shared.token_hash.clone(),
        );
        let mut future = Box::pin(async move {
            let _guard = guard;
            run_terminal_outcome_delivery(ctx, state).await
        });
        assert!(
            !poll_at_most(&mut future, 1),
            "stop inside real gateway await"
        );
        assert!(!driver.observations().is_empty());
        assert_eq!(driver.completed_publications(), 0);
        inflight::save_inflight_state(&successor).unwrap();
        let before = serde_json::to_value(
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, DRIVER_CHANNEL_ID)
                .unwrap(),
        )
        .unwrap();
        drop(future);
        let after = serde_json::to_value(
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, DRIVER_CHANNEL_ID)
                .expect("successor row survives old future"),
        )
        .unwrap();
        assert_eq!(after, before, "same user/id-0 is not the same episode");
        assert!(
            abandon_request_store::load_pending(&ProviderKind::Claude, &driver.shared.token_hash)
                .is_empty(),
            "old actor must not enqueue an abort PATCH for successor's card"
        );
        assert_eq!(driver.completed_publications(), 0);
    }
}

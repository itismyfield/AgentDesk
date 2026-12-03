pub(in crate::services::discord) use super::handoff_fixture_test_support::{
    dispatch_process_handoff, runtime_seed,
};
use super::*;
use crate::services::discord::inflight::{GuardedSaveOutcome, save_inflight_state};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};

#[tokio::test]
async fn transient_runtime_stamp_io_error_restores_local_and_requeues_exact_handoff() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().expect("runtime root parent");
    let blocked_root = temp.path().join("blocked-root");
    std::fs::write(&blocked_root, b"not a directory").expect("block runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        &blocked_root,
    );
    let provider = ProviderKind::Codex;
    let mut state = runtime_seed(provider.clone(), 42_592_604);
    let baseline = state.clone();
    let message = RuntimeHandoffLoopMessage::RuntimeReady {
        handoff: RuntimeHandoff::CodexTui {
            rollout_path: "/runtime/transient-retry.jsonl".to_string(),
            thread_id: Some("codex-thread-retry".to_string()),
            tmux_session_name: "AgentDesk-codex-runtime-retry".to_string(),
            last_offset: 8_192,
        },
    };
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mut state_dirty = false;

    let observed = dispatch_process_handoff(
        &shared,
        &provider,
        &mut state,
        message.clone(),
        &mut state_dirty,
        true,
    )
    .await;

    assert_eq!(observed.outcome, Some(GuardedSaveOutcome::IoError));
    assert_eq!(observed.retry_message, Some(message));
    assert!(!observed.terminal_control_ready_observed);
    assert_eq!(observed.tmux_last_offset, None);
    assert!(observed.watcher_delivery_pin.is_none());
    assert_eq!(
        observed.watcher_owner_channel_id,
        ChannelId::new(state.channel_id)
    );
    assert!(
        observed.terminal_control_drain_until.is_some(),
        "done=true retry must retain its residual lifecycle deadline",
    );
    assert!(
        !state_dirty,
        "the identity-mutated projection must not leak into generic dirty flush retry"
    );
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        serde_json::to_value(&baseline).unwrap(),
        "transient stamp failure must restore the exact pre-mutation local snapshot"
    );
}

async fn assert_reowned_watcher_handoff_has_no_side_effects(
    message: RuntimeHandoffLoopMessage,
    channel_id: u64,
) {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().expect("runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let provider = ProviderKind::Codex;
    let mut stale = runtime_seed(provider.clone(), channel_id);
    let mut successor = stale.clone();
    successor.user_msg_id = 99_999;
    successor.output_path = Some("/runtime/successor.jsonl".to_string());
    save_inflight_state(&successor).expect("seed successor row");
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mut state_dirty = false;

    let observed = dispatch_process_handoff(
        &shared,
        &provider,
        &mut stale,
        message,
        &mut state_dirty,
        false,
    )
    .await;

    assert!(
        observed
            .outcome
            .is_some_and(GuardedSaveOutcome::is_identity_mismatch_legacy)
    );
    assert!(observed.retry_message.is_none());
    assert_eq!(observed.claim_outcome, WatcherHandoffClaimOutcome::None);
    assert!(!observed.tmux_handed_off);
    assert!(!observed.watcher_relay_available);
    assert_eq!(observed.watcher_slots, 0);
    assert!(!state_dirty);
}

#[tokio::test]
async fn runtime_ready_reowned_row_never_claims_or_starts_watcher() {
    assert_reowned_watcher_handoff_has_no_side_effects(
        RuntimeHandoffLoopMessage::RuntimeReady {
            handoff: RuntimeHandoff::CodexTui {
                rollout_path: "/runtime/stale-codex.jsonl".to_string(),
                thread_id: None,
                tmux_session_name: "AgentDesk-codex-stale-runtime".to_string(),
                last_offset: 8_192,
            },
        },
        42_592_604,
    )
    .await;
}

// Watcher claims, and so Herdr admission, exist only on Unix.

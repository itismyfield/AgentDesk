use super::handoff_fixture_test_support::dispatch_process_handoff_with_pin;
pub(in crate::services::discord) use super::handoff_fixture_test_support::{
    dispatch_process_handoff, runtime_seed,
};
use super::*;
use crate::services::discord::inflight::{
    GuardedSaveOutcome, load_inflight_state, save_inflight_state,
};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};

#[cfg(unix)]
fn live_watcher_handle(tmux_session_name: &str, output_path: &str) -> TmuxWatcherHandle {
    TmuxWatcherHandle {
        tmux_session_name: tmux_session_name.to_string(),
        output_path: output_path.to_string(),
        paused: Arc::new(AtomicBool::new(false)),
        resume_offset: Arc::new(std::sync::Mutex::new(None)),
        cancel: Arc::new(AtomicBool::new(false)),
        pause_epoch: Arc::new(AtomicU64::new(0)),
        turn_delivered: Arc::new(AtomicBool::new(false)),
        last_heartbeat_ts_ms: Arc::new(AtomicI64::new(super::super::tmux_watcher_now_ms())),
    }
}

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

#[cfg(unix)]
#[rustfmt::skip]
async fn assert_claim_eviction_fails_closed(channel_id: u64, message: RuntimeHandoffLoopMessage) {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
    let provider = ProviderKind::Codex;
    let mut state = runtime_seed(provider.clone(), channel_id);
    save_inflight_state(&state).unwrap();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (tmux, output) = match &message {
        RuntimeHandoffLoopMessage::TmuxReady { tmux_session_name, output_path, .. } => (tmux_session_name, output_path),
        RuntimeHandoffLoopMessage::RuntimeReady { handoff: RuntimeHandoff::CodexTui { tmux_session_name, rollout_path, .. } } => (tmux_session_name, rollout_path),
        _ => unreachable!(),
    };    shared.tmux_watchers.insert(ChannelId::new(channel_id), live_watcher_handle(tmux, output));
    let _eviction = crate::services::discord::tmux::evict_claim_before_adoption_for_test(ChannelId::new(channel_id));
    let mut dirty = false;
    let observed = dispatch_process_handoff(&shared, &provider, &mut state, message, &mut dirty, false).await;
    assert_eq!((observed.outcome, observed.claim_outcome), (Some(GuardedSaveOutcome::Saved), WatcherHandoffClaimOutcome::None));
    assert!(!observed.tmux_handed_off && !observed.watcher_relay_available && observed.watcher_delivery_pin.is_none());
    assert_eq!(state.effective_relay_owner_kind(), crate::services::discord::inflight::RelayOwnerKind::None);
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

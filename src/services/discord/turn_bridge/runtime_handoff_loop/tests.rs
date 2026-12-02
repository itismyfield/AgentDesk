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

#[cfg(unix)]
#[rustfmt::skip]
#[tokio::test(flavor = "current_thread")]
async fn runtime_adoption_rejects_claim_evicted_before_publication() {
    assert_claim_eviction_fails_closed(42_592_609, RuntimeHandoffLoopMessage::RuntimeReady { handoff: RuntimeHandoff::CodexTui { rollout_path: "/runtime/claim-evicted.jsonl".into(), thread_id: None, tmux_session_name: "AgentDesk-codex-claim-evicted".into(), last_offset: 10_240 } }).await;
}

#[tokio::test]
async fn process_ready_skips_reowned_row_and_does_not_queue_stale_flush() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().expect("runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let provider = ProviderKind::Claude;
    let mut state = runtime_seed(provider.clone(), 42_592_602);
    let mut newer = state.clone();
    newer.user_msg_id = 99_999;
    newer.output_path = Some("/runtime/newer-turn.jsonl".to_string());
    save_inflight_state(&newer).expect("seed re-owned row");
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mut state_dirty = false;

    let outcome = dispatch_process_handoff(
        &shared,
        &provider,
        &mut state,
        RuntimeHandoffLoopMessage::ProcessReady {
            output_path: "/runtime/stale-process.jsonl".to_string(),
            session_name: "stale-process-session".to_string(),
            last_offset: 8192,
        },
        &mut state_dirty,
        false,
    )
    .await;

    assert!(
        outcome
            .outcome
            .is_some_and(GuardedSaveOutcome::is_identity_mismatch_legacy)
    );
    assert!(outcome.retry_message.is_none());
    assert!(
        !state_dirty,
        "a stale handoff must not queue a later whole-row flush"
    );
    let persisted = load_inflight_state(&provider, state.channel_id).expect("preserved row");
    assert_eq!(persisted.user_msg_id, 99_999);
    assert_eq!(
        persisted.output_path.as_deref(),
        Some("/runtime/newer-turn.jsonl")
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

// Watcher claims, and so Herdr admission, exist only on Unix.
#[cfg(unix)]
#[path = "herdr_owner_tests.rs"]
mod herdr_owner;

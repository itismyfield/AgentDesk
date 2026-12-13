use crate::services::agent_protocol::RuntimeHandoff;
use crate::services::discord::TmuxWatcherHandle;
use crate::services::discord::inflight::{
    GuardedSaveOutcome, load_inflight_state, save_inflight_state,
};
use crate::services::discord::turn_bridge::runtime_handoff_loop::{
    RuntimeHandoffLoopMessage,
    handoff_fixture_test_support::{dispatch_process_handoff, runtime_seed},
};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};

#[tokio::test]
async fn codex_runtime_ready_row_absent_still_cannot_claim_a_watcher() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Codex;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mut state = runtime_seed(provider.clone(), 62_841_780);
    state.turn_nonce = Some("row-absent-replacement".into());
    let mut dirty = false;
    let observed = dispatch_process_handoff(
        &shared,
        &provider,
        &mut state,
        RuntimeHandoffLoopMessage::RuntimeReady {
            handoff: RuntimeHandoff::CodexTui {
                rollout_path: "/fixture/absent-native.jsonl".into(),
                thread_id: Some("absent-native".into()),
                tmux_session_name: "AgentDesk-codex-absent-replacement".into(),
                last_offset: 0,
            },
        },
        &mut dirty,
        false,
    )
    .await;
    assert_eq!(observed.outcome, Some(GuardedSaveOutcome::RowAbsent));
    assert_eq!(observed.watcher_slots, 0);
    assert!(load_inflight_state(&provider, state.channel_id).is_none());
}

fn live_watcher_handle(tmux_session_name: &str, output_path: &str) -> TmuxWatcherHandle {
    TmuxWatcherHandle {
        tmux_session_name: tmux_session_name.to_string(),
        output_path: output_path.to_string(),
        paused: Arc::new(AtomicBool::new(false)),
        resume_offset: Arc::new(std::sync::Mutex::new(None)),
        cancel: Arc::new(AtomicBool::new(false)),
        pause_epoch: Arc::new(AtomicU64::new(0)),
        turn_delivered: Arc::new(AtomicBool::new(false)),
        last_heartbeat_ts_ms: Arc::new(AtomicI64::new(
            crate::services::discord::tmux_watcher_now_ms(),
        )),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn thread_wrapper_ready_keeps_the_parent_watcher_and_child_delivery_separate() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let parent_channel_id = ChannelId::new(42_592_699);
    let thread_channel_id = 42_592_700;
    let tmux_session_name = "AgentDesk-claude-4984-thread-follow-up";
    let output_path = "/runtime/4984-thread-follow-up.jsonl";
    let mut state = runtime_seed(provider.clone(), thread_channel_id);
    state.logical_channel_id = Some(parent_channel_id.get());
    state.thread_id = Some(thread_channel_id);
    save_inflight_state(&state).expect("seed thread inflight row");
    let shared = crate::services::discord::make_shared_data_for_tests();
    let parent = live_watcher_handle(tmux_session_name, output_path);
    let parent_cancel = parent.cancel.clone();
    shared.tmux_watchers.insert(parent_channel_id, parent);
    let mut state_dirty = false;

    let observed = dispatch_process_handoff(
        &shared,
        &provider,
        &mut state,
        RuntimeHandoffLoopMessage::RuntimeReady {
            handoff: RuntimeHandoff::LegacyTmuxWrapper {
                output_path: output_path.to_string(),
                input_fifo_path: String::new(),
                tmux_session_name: tmux_session_name.to_string(),
                last_offset: 4096,
            },
        },
        &mut state_dirty,
        true,
    )
    .await;
    assert_eq!(observed.outcome, Some(GuardedSaveOutcome::Saved));
    assert_eq!(observed.watcher_owner_channel_id.get(), thread_channel_id);
    assert_eq!(observed.watcher_slots, 1);
    assert!(Arc::ptr_eq(
        &shared.tmux_watchers.get(&parent_channel_id).unwrap().cancel,
        &parent_cancel
    ));
    assert!(!parent_cancel.load(std::sync::atomic::Ordering::Acquire));
    let saved = load_inflight_state(&provider, thread_channel_id).unwrap();
    assert_eq!(saved.last_offset, 4096);
    assert_eq!(saved.output_path.as_deref(), Some(output_path));
    assert!(saved.input_fifo_path.is_none());
    assert_ne!(
        saved.watcher_owner_channel_id,
        Some(parent_channel_id.get())
    );
    assert_ne!(
        saved.effective_relay_owner_kind(),
        crate::services::discord::inflight::RelayOwnerKind::Watcher
    );
}

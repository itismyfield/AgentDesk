use crate::services::agent_protocol::{RuntimeHandoff, RuntimeHandoffKind};
use crate::services::discord::TmuxWatcherHandle;
use crate::services::discord::admin_host_guard::tests::Recorder;
use crate::services::discord::inflight::{self, InflightTurnIdentity};
use crate::services::discord::inflight::{
    GuardedSaveOutcome, load_inflight_state, save_inflight_state,
};
use crate::services::discord::queue_dispatch::kickoff::install_owner_race_pause;
use crate::services::discord::shared_state::test_rest;
use crate::services::discord::task_supervisor::{
    self, watcher_completion, watcher_spawn_observation,
};
use crate::services::discord::turn_bridge::WatcherHandoffClaimOutcome;
use crate::services::discord::turn_bridge::runtime_handoff_loop::{
    RuntimeHandoffLoopMessage,
    handoff_fixture_test_support::{dispatch_process_handoff, runtime_seed},
};
use crate::services::discord::turn_presence::activity;
use crate::services::provider::ProviderKind;
use crate::services::provider_teardown::test_support::FakeTmux;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use crate::services::discord::turn_bridge::adopt_codex_replacement_for_test;

async fn until(mut ready: impl FnMut() -> bool, why: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{why}"));
}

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
    assert_eq!(observed.claim_outcome, WatcherHandoffClaimOutcome::None);
    assert_eq!(observed.watcher_slots, 0);
    assert!(!observed.tmux_handed_off && !observed.watcher_relay_available);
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
async fn thread_follow_up_tmux_ready_claim_records_intended_classification_4984() {
    let _locks = crate::services::observability::lock_env_then_runtime();
    crate::services::observability::reset_for_tests();
    let root = tempfile::tempdir().expect("runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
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
    shared.tmux_watchers.insert(
        parent_channel_id,
        live_watcher_handle(tmux_session_name, output_path),
    );
    let mut state_dirty = false;

    let observed = dispatch_process_handoff(
        &shared,
        &provider,
        &mut state,
        RuntimeHandoffLoopMessage::TmuxReady {
            output_path: output_path.to_string(),
            input_fifo_path: "/runtime/4984-thread-follow-up.input".to_string(),
            tmux_session_name: tmux_session_name.to_string(),
            last_offset: 0,
        },
        &mut state_dirty,
        false,
    )
    .await;

    assert_eq!(observed.outcome, Some(GuardedSaveOutcome::Saved));
    assert_eq!(observed.watcher_owner_channel_id, parent_channel_id);
    let classification = crate::services::observability::events::recent(20)
        .into_iter()
        .find(|event| {
            event.event_type == "invariant_violation"
                && event.payload["invariant"] == "watcher_cross_channel_tmux_claim_observed"
        })
        .expect("runtime handoff must persist the intended thread follow-up classification");
    assert_eq!(
        classification.payload["details"]["claim_classification"],
        "intended_thread_follow_up"
    );
    assert_eq!(
        classification.payload["details"]["thread_parent_provenance"],
        "persisted_inflight"
    );
}

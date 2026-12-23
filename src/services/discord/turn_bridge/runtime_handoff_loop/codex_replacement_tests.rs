use crate::services::agent_protocol::RuntimeHandoff;
use crate::services::discord::inflight::{GuardedSaveOutcome, load_inflight_state};
use crate::services::discord::turn_bridge::runtime_handoff_loop::{
    RuntimeHandoffLoopMessage,
    handoff_fixture_test_support::{dispatch_process_handoff, runtime_seed},
};
use crate::services::provider::ProviderKind;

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
    assert!(load_inflight_state(&provider, state.channel_id).is_none());
}

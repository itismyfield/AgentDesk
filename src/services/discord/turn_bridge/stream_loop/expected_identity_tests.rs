use super::exit_reconcile::RETAINED_STREAM_RETRY_BACKOFF;
use super::tool_arms::{StreamToolArmOutcome, reconcile_exact_stream_frame_after_tool_outcome};
use super::{
    refresh_stream_tick_expected_identity_after_handoff, retained_stream_retry_backoff,
    should_exit_completed_turn_on_cancel, stream_loop_should_continue,
};
use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::inflight::{
    GuardedSaveOutcome, InflightTurnIdentity, InflightTurnState, load_inflight_state,
    save_inflight_state, stamp_runtime_handoff_if_matches_identity,
};
use crate::services::discord::turn_bridge::detached_current_msg_id_from_durable;
use crate::services::discord::turn_bridge::stream_tick::guarded_persist::persist_stream_tick_state;
use crate::services::provider::ProviderKind;
use serenity::model::id::ChannelId;

fn owner_state(channel_id: u64, user_msg_id: u64, tmux_session: Option<&str>) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Codex,
        channel_id,
        Some("adk-stream-handoff".to_string()),
        343_742_347_365_974_026,
        user_msg_id,
        18,
        "user prompt".to_string(),
        Some("session".to_string()),
        tmux_session.map(str::to_string),
        Some("/tmp/AgentDesk-codex-stream-handoff.jsonl".to_string()),
        Some("/tmp/AgentDesk-codex-stream-handoff.input".to_string()),
        512,
    );
    state.last_offset = 512;
    state
}

fn with_runtime_root(test: impl FnOnce()) {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    test();
}

#[test]
fn done_terminal_tool_result_io_retry_survives_and_replays_exactly_once() {
    let now = std::time::Instant::now();
    let mut pending = std::collections::VecDeque::new();
    let mut tool_retry_retained = false;
    let exact_frame = StreamMessage::ToolResult {
        content: "terminal retry payload".to_string(),
        is_error: true,
        tool_use_id: Some("tool-4259-r10".to_string()),
    };

    assert!(reconcile_exact_stream_frame_after_tool_outcome(
        &mut pending,
        exact_frame,
        StreamToolArmOutcome::RetryExactFrame,
        &mut tool_retry_retained,
    ));
    assert!(stream_loop_should_continue(
        true,
        None,
        false,
        tool_retry_retained,
        now,
    ));

    let replay = pending.pop_front().expect("retained exact ToolResult");
    assert!(matches!(
        &replay,
        StreamMessage::ToolResult {
            content,
            is_error: true,
            tool_use_id: Some(tool_use_id),
        } if content == "terminal retry payload" && tool_use_id == "tool-4259-r10"
    ));
    assert!(!reconcile_exact_stream_frame_after_tool_outcome(
        &mut pending,
        replay,
        StreamToolArmOutcome::Continue,
        &mut tool_retry_retained,
    ));
    assert!(!tool_retry_retained);
    assert!(
        pending.is_empty(),
        "the successful replay must not be duplicated"
    );
    assert!(!stream_loop_should_continue(
        true,
        None,
        false,
        tool_retry_retained,
        now,
    ));
}

#[test]
fn identity_mismatch_handoff_does_not_recapture_or_authorize_stream_tick_flush() {
    with_runtime_root(|| {
        let channel = ChannelId::new(4_836_002);
        let mut stale = owner_state(channel.get(), 77_010, None);
        let mut expected = InflightTurnIdentity::from_state(&stale);
        let mut persisted_baseline = stale.clone();
        stale.tmux_session_name = Some("AgentDesk-codex-stale-handoff".to_string());

        let mut successor = owner_state(channel.get(), 99_999, Some("AgentDesk-codex-successor"));
        successor.full_response = "successor answer".to_string();
        successor.last_offset = 8_192;
        save_inflight_state(&successor).expect("seed successor row");

        refresh_stream_tick_expected_identity_after_handoff(
            &mut expected,
            &mut persisted_baseline,
            &stale,
            Some(GuardedSaveOutcome::SuccessorOwned),
        );
        assert_eq!(expected.tmux_session_name, None);

        stale.full_response = "stale answer".to_string();
        stale.last_offset = 1_024;
        let mut expected_current_message = (stale.current_msg_id, stale.current_msg_len);
        let mut current_msg_id = detached_current_msg_id_from_durable(stale.current_msg_id);
        assert!(
            persist_stream_tick_state(
                &mut persisted_baseline,
                &mut stale,
                &expected,
                &mut expected_current_message,
                &mut current_msg_id,
                channel,
                "turn_bridge::stream_loop::mismatched_handoff_test",
            )
            .is_identity_mismatch_legacy()
        );
        let persisted =
            load_inflight_state(&ProviderKind::Codex, channel.get()).expect("persisted row");
        assert_eq!(persisted.user_msg_id, 99_999);
        assert_eq!(persisted.full_response, "successor answer");
        assert_eq!(persisted.last_offset, 8_192);
    });
}

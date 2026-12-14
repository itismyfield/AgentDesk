use super::{RecoveryCompletionOutcome, recovery_status_panel};
use crate::services::agent_protocol::StatusEvent;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::{ChannelId, MessageId};
use std::sync::{Arc, Mutex};

fn state_for_recovery(user_msg_id: u64) -> super::inflight::InflightTurnState {
    serde_json::from_value(serde_json::json!({
        "version": 9,
        "provider": "claude",
        "channel_id": 4243,
        "channel_name": "adk-cc",
        "request_owner_user_id": 7,
        "user_msg_id": user_msg_id,
        "current_msg_id": user_msg_id + 1,
        "current_msg_len": 0,
        "user_text": "prompt",
        "source": "text",
        "session_id": "session",
        "tmux_session_name": "AgentDesk-claude-adk-cc",
        "output_path": "/tmp/claude-transcript.jsonl",
        "input_fifo_path": null,
        "last_offset": 0,
        "full_response": "",
        "response_sent_offset": 0,
        "started_at": "2026-01-01 00:00:00",
        "updated_at": "2026-01-01 00:00:00"
    }))
    .expect("recovery test inflight state")
}

#[test]
fn emitted_lets_callers_proceed_with_dispatch_finalize() {
    assert!(RecoveryCompletionOutcome::Emitted.should_proceed());
}

#[test]
fn completion_skips_zero_persisted_status_then_uses_nonzero_snapshot() {
    let mut snapshot = state_for_recovery(9101);
    snapshot.status_message_id = Some(3003);
    let mut persisted = state_for_recovery(9101);
    persisted.status_message_id = Some(0);

    let status_msg_id =
        recovery_status_panel::message_id_for_completion(&snapshot, Some(&persisted));

    assert_eq!(status_msg_id, Some(super::MessageId::new(3003)));
}

#[tokio::test]
async fn recovery_status_panel_completion_producer_threads_sniffed_background_agent_pending() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (pending, channel_raw) in [(true, 4_047_311), (false, 4_047_312)] {
        let shared = super::super::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let mut state = state_for_recovery(9101);
        state.channel_id = channel_raw;
        state.tmux_session_name = Some("AgentDesk-claude-recovery-background-test".to_string());
        let channel_id = ChannelId::new(state.channel_id);
        let observed_tmux_session = Arc::new(Mutex::new(Vec::new()));
        let sniffer_observed_tmux_session = observed_tmux_session.clone();
        let sink_shared = shared.clone();

        let outcome = super::complete_recovery_status_panel_with_sniffer_and_sink(
            &state,
            move |tmux_session_name| async move {
                sniffer_observed_tmux_session
                    .lock()
                    .expect("observed tmux session lock")
                    .push(tmux_session_name);
                pending
            },
            move |background_agent_pending| async move {
                sink_shared.ui.placeholder_live_events.push_status_event(
                    channel_id,
                    StatusEvent::TurnCompleted {
                        background: false,
                        background_agent_pending,
                    },
                );
                true
            },
        )
        .await;

        assert_eq!(outcome, RecoveryCompletionOutcome::Emitted);
        assert_eq!(
            observed_tmux_session
                .lock()
                .expect("observed tmux session lock")
                .as_slice(),
            &[Some(
                "AgentDesk-claude-recovery-background-test".to_string()
            )]
        );

        let rendered = shared
            .ui
            .placeholder_live_events
            .render_completion_footer(channel_id, &provider, "⠸");
        let block_has_background_agents = rendered
            .block
            .as_deref()
            .is_some_and(|block| block.contains("Background agents"));

        assert_eq!(rendered.has_unfinished_entries, pending);
        assert_eq!(block_has_background_agents, pending);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn recovered_notices_record_bodies_without_counting_neutral_markers() {
    use crate::services::discord::krx_tui_o_test_host::repost_io::Mock;
    use crate::services::discord::outbound::raw_output::tests as observation;
    if observation::isolated(
        concat!(
            module_path!(),
            "::recovered_notices_record_bodies_without_counting_neutral_markers"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
    ) {
        return;
    }
    let journal = observation::journal().await;
    let mut row = state_for_recovery(9904);
    row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    let neutral = super::RECOVERY_NEUTRAL_NOTICE;
    let partial = format!("saved answer\n\n{neutral}");
    for (entry, text) in [
        ("notice", "saved provider answer"),
        ("notice", ""),
        ("notice", neutral),
        ("notice", partial.as_str()),
        ("terminal", neutral),
        ("worktree", "fixture worktree is unavailable"),
    ] {
        let mock = Mock::start(vec![observation::message(9904)]).await;
        let http = Arc::new(observation::client(&mock));
        let shared = crate::services::discord::make_shared_data_for_tests();
        let outcome = match entry {
            "worktree" => {
                super::completion_delivery::observe_worktree_recovery_refusal(
                    &row,
                    super::relay_recovered_terminal_text_to_placeholder(
                        &http,
                        &shared,
                        ChannelId::new(row.channel_id),
                        Some(MessageId::new(row.current_msg_id)),
                        &format!("❌ {text}\nmain workspace fallback blocked."),
                        None,
                    ),
                )
                .await
            }
            "terminal" => {
                super::relay_recovered_terminal_text_to_placeholder(
                    &http,
                    &shared,
                    ChannelId::new(row.channel_id),
                    Some(MessageId::new(row.current_msg_id)),
                    text,
                    None,
                )
                .await
            }
            _ => {
                super::relay_recovery_terminal_notice(
                    &http,
                    &shared,
                    &ProviderKind::Claude,
                    &row,
                    text,
                )
                .await
            }
        };
        assert_eq!(outcome, super::RecoveryRelayOutcome::Delivered, "{entry}");
        assert_eq!(
            mock.requests().len(),
            usize::from(!text.is_empty()),
            "{entry}"
        );
    }
    observation::flushed().await;
    let recorded: Vec<serde_json::Value> = std::fs::read_to_string(journal)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|row: &serde_json::Value| row["kind"] == "target")
        .collect();
    assert_eq!(
        recorded.len(),
        4,
        "two real bodies, including a partial before a notice; registered notices are excluded"
    );
    for event in recorded {
        assert_eq!(event["census"]["site"], "W30");
        assert_eq!(event["census"]["reason"], "NO_CLAIM");
        assert_eq!(event["census"]["binding_mode"], "TUI");
    }
}

use super::authority::{VisibleMutationAuthority, fence_tool_visible_mutation};
use super::*;

fn bridge_state(channel_id: u64) -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Codex,
        channel_id,
        Some("adk-4259-r8".to_string()),
        42_001,
        77_010,
        18,
        "queued restart".to_string(),
        Some("session".to_string()),
        Some("AgentDesk-codex-r8-restart".to_string()),
        Some("/tmp/AgentDesk-codex-r8-restart.jsonl".to_string()),
        None,
        512,
    )
}

#[test]
fn transient_terminal_tool_result_fence_requeues_the_exact_frame_at_front() {
    let mut pending = std::collections::VecDeque::from([StreamMessage::Text {
        content: "later frame".to_string(),
    }]);
    let frame = StreamMessage::ToolResult {
        content: "exact terminal payload".to_string(),
        is_error: true,
        tool_use_id: Some("tool-4259-r9".to_string()),
    };
    let mut retry_retained = false;
    assert!(reconcile_exact_stream_frame_after_tool_outcome(
        &mut pending,
        frame,
        StreamToolArmOutcome::RetryExactFrame,
        &mut retry_retained,
    ));
    assert!(retry_retained);
    let Some(StreamMessage::ToolResult {
        content,
        is_error,
        tool_use_id,
    }) = pending.pop_front()
    else {
        panic!("exact ToolResult must remain at queue front");
    };
    assert_eq!(content, "exact terminal payload");
    assert!(is_error);
    assert_eq!(tool_use_id.as_deref(), Some("tool-4259-r9"));
    assert!(matches!(
        pending.pop_front(),
        Some(StreamMessage::Text { content }) if content == "later frame"
    ));
}

/// The demonstrated post-save damage that moved `any_tool_used` /
/// `has_post_tool_text` OUT of the exclusion list and INTO the re-seed, driven
/// through production code at every link — no hand-wired staging:
///
/// 1. `persist_watcher_stream_progress_locked` (the real watcher writer) stamps
///    both flags `true` on the durable row. It writes them unconditionally and
///    touches no relay-owner field, so the strict fence's `authority_changed`
///    check does not trip.
/// 2. The real `fence_tool_visible_mutation` saves and returns `Saved`, and
///    the merge keeps the durable `true` because the loop's `false` equals the
///    baseline (`apply_local_change_if_durable_unchanged` needs
///    `local != before`). `inflight_state` now says `true`.
/// 3. The real `run_bridge_stream_tick` runs its `authority_preflight`, whose
///    `stage_tick_state_for_guard!` pushes the loop locals back into the row.
/// 4. Without the re-seed those locals are still `false` while the baseline is
///    `true`, so `local != before && durable == before` fires and the durable
///    row is REWOUND to `false` — structurally the same rewind this module
///    already records for `response_sent_offset`.
#[tokio::test(flavor = "current_thread")]
async fn watcher_stamped_tool_flags_survive_the_fence_and_the_next_real_stream_tick() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _env_guard = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());

    let channel = ChannelId::new(42_593_140);
    let mut inflight_state = bridge_state(channel.get());
    inflight_state.current_msg_id = 1_552_091_866_667_000_000;
    inflight_state.current_msg_len = 4;
    inflight_state.full_response = "base".to_string();
    assert!(
        !inflight_state.any_tool_used && !inflight_state.has_post_tool_text,
        "the seeded row must start where the bridge loop starts",
    );
    crate::services::discord::inflight::save_inflight_state(&inflight_state)
        .expect("seed bridge-owned row");
    let expected =
        crate::services::discord::inflight::InflightTurnIdentity::from_state(&inflight_state);
    let mut baseline = inflight_state.clone();
    let mut expected_current_message = (
        inflight_state.current_msg_id,
        inflight_state.current_msg_len,
    );

    assert_eq!(
        crate::services::discord::inflight::persist_watcher_stream_progress_locked(
            &ProviderKind::Codex,
            channel.get(),
            Some(&expected),
            "AgentDesk-codex-r8-restart",
            crate::services::discord::inflight::WatcherStreamProgressPatch {
                current_msg_id: None,
                full_response: "base".to_string(),
                response_sent_offset: 0,
                current_tool_line: None,
                prev_tool_status: None,
                task_notification_kind: None,
                any_tool_used: true,
                has_post_tool_text: true,
                streaming_rollover_frozen_msg_ids: Vec::new(),
            },
        ),
        crate::services::discord::inflight::WatcherProgressOutcome::Saved,
    );

    let shared = crate::services::discord::make_shared_data_for_tests();
    let gateway: std::sync::Arc<dyn TurnGateway> =
        std::sync::Arc::new(crate::services::discord::gateway::HeadlessGateway);

    let mut current_msg_id = crate::services::discord::turn_bridge::current_message_anchor::detached_current_msg_id_from_durable(
        inflight_state.current_msg_id,
    );
    let mut full_response = "base".to_string();
    let mut response_sent_offset = 0usize;
    let mut confirmed_offset = 0usize;
    // The tool-arm loop locals. The bridge has not observed the tool use the
    // watcher already recorded, so both are still the turn's starting value.
    let mut any_tool_used = false;
    let mut has_post_tool_text = false;

    let actor_nonce = baseline.turn_nonce.clone();
    let authority = fence_tool_visible_mutation(&mut StreamToolAuthorityContext {
        shared_owned: &shared,
        gateway: &gateway,
        persisted_inflight_baseline: &mut baseline,
        inflight_state: &mut inflight_state,
        stream_tick_expected_identity: &expected,
        expected_current_message: &mut expected_current_message,
        current_msg_id: &mut current_msg_id,
        full_response: &mut full_response,
        response_sent_offset: &mut response_sent_offset,
        confirmed_offset: &mut confirmed_offset,
        any_tool_used: &mut any_tool_used,
        has_post_tool_text: &mut has_post_tool_text,
        captured_nonce: actor_nonce.as_deref(),
    });
    assert_eq!(
        authority,
        VisibleMutationAuthority::Authorized,
        "a watcher that touches no relay-owner field must not end bridge authority",
    );
    assert!(
        inflight_state.any_tool_used && inflight_state.has_post_tool_text,
        "the guarded save must have adopted the watcher's flags into the row",
    );
    // Snapshotted, not asserted yet: the tick below re-seeds these locals from
    // the row on its own, so the DURABLE assert at the end is what carries the
    // end-to-end claim. Asserting here first would short-circuit a mutant before
    // it could show the rewind.
    let loop_locals_after_fence = (any_tool_used, has_post_tool_text);

    let mut state_dirty = false;
    let mut last_session_panel_lifecycle_refresh = tokio::time::Instant::now();
    let mut status_panel_dirty = false;
    let mut spin_idx = 0usize;
    let mut last_status_panel_edit = tokio::time::Instant::now();
    let mut last_status_edit = tokio::time::Instant::now();
    let mut status_panel_msg_id: Option<MessageId> = None;
    let mut last_status_panel_text = String::new();
    let mut watcher_owns_assistant_relay = false;
    let mut watcher_relay_available_for_turn = false;
    let tick_delivery_pin = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    shared.tmux_watchers.insert(
        channel,
        crate::services::discord::TmuxWatcherHandle {
            tmux_session_name: "AgentDesk-tool-flag-tick-pin".into(),
            output_path: "/tmp/tool-flag-tick-pin.jsonl".into(),
            paused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resume_offset: std::sync::Arc::new(std::sync::Mutex::new(None)),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pause_epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            turn_delivered: std::sync::Arc::clone(&tick_delivery_pin),
            last_heartbeat_ts_ms: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(
                crate::services::discord::tmux_watcher_now_ms(),
            )),
        },
    );
    inflight_state
        .set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);
    inflight_state.set_watcher_owner_channel_id(channel.get());
    crate::services::discord::inflight::save_inflight_state(&inflight_state)
        .expect("publish watcher-owned tick row");
    baseline.clone_from(&inflight_state);
    let mut watcher_delivery_pin = None;
    let mut standby_relay_owns_output = false;
    let mut watcher_owner_channel_id = ChannelId::new(1);
    let mut streaming_rollover_frozen_msg_ids: Vec<MessageId> = Vec::new();
    let mut pending_current_message_candidate: Option<MessageId> = None;
    let mut bridge_created_response_placeholder_msg_id: Option<MessageId> = None;
    let mut last_edit_text = String::new();
    let mut first_answer_relayed = true;
    let mut current_tool_line: Option<String> = None;
    let mut prev_tool_status: Option<String> = None;
    let mut last_tool_name: Option<String> = None;
    let mut last_tool_summary: Option<String> = None;
    let mut tmux_last_offset: Option<u64> = None;
    let mut bridge_spans = crate::services::discord::turn_bridge::bridge_latency_spans::BridgeLatencySpans::starting_at(
        std::time::Instant::now(),
    );
    let mut status_panel_generation = 0u64;
    let mut pending_long_running_open_after_state_save = None;
    let mut pending_long_running_retarget_after_state_save = None;
    let mut long_running_placeholder_active = None;
    let mut session_row_writer =
        crate::services::discord::turn_bridge::session_row_writer::SessionRowWriter::new();
    let mut last_inflight_long_run_heartbeat = std::time::Instant::now();

    let actor_nonce = baseline.turn_nonce.clone();
    let tick_outcome = crate::services::discord::turn_bridge::stream_tick::run_bridge_stream_tick(
        crate::services::discord::turn_bridge::stream_tick::BridgeStreamTickContext {
            shared_owned: shared.clone(),
            gateway: gateway.clone(),
            channel_id: channel,
            provider: &ProviderKind::Codex,
            turn_id: "tool-flag-reseed-turn",
            expected_identity: &expected,
            captured_nonce: actor_nonce.as_deref(),
            status_interval: std::time::Duration::from_secs(3_600),
            single_message_panel_footer_mode: false,
            footer_owner:
                crate::services::discord::footer_view_reconciler::CompletionFooterOwner::new(
                    77_010, 0,
                ),
            status_panel_started_at: 0,
            done: false,
            dispatch_id: None,
            adk_session_key: None,
            adk_session_name: None,
            adk_session_info: None,
            adk_cwd: None,
            role_binding: None,
            spinner: &["|"],
            live_long_run_heartbeat_interval: std::time::Duration::from_secs(3_600),
        },
        crate::services::discord::turn_bridge::stream_tick::BridgeStreamTickState {
            state_dirty: &mut state_dirty,
            last_session_panel_lifecycle_refresh: &mut last_session_panel_lifecycle_refresh,
            status_panel_dirty: &mut status_panel_dirty,
            spin_idx: &mut spin_idx,
            last_status_panel_edit: &mut last_status_panel_edit,
            last_status_edit: &mut last_status_edit,
            status_panel_msg_id: &mut status_panel_msg_id,
            last_status_panel_text: &mut last_status_panel_text,
            watcher_owns_assistant_relay: &mut watcher_owns_assistant_relay,
            watcher_relay_available_for_turn: &mut watcher_relay_available_for_turn,
            watcher_delivery_pin: &mut watcher_delivery_pin,
            standby_relay_owns_output: &mut standby_relay_owns_output,
            watcher_owner_channel_id: &mut watcher_owner_channel_id,
            full_response: &mut full_response,
            response_sent_offset: &mut response_sent_offset,
            bridge_confirmed_response_sent_offset: &mut confirmed_offset,
            streaming_rollover_frozen_msg_ids: &mut streaming_rollover_frozen_msg_ids,
            current_msg_id: &mut current_msg_id,
            expected_current_message: &mut expected_current_message,
            pending_current_message_candidate: &mut pending_current_message_candidate,
            bridge_created_response_placeholder_msg_id:
                &mut bridge_created_response_placeholder_msg_id,
            last_edit_text: &mut last_edit_text,
            first_answer_relayed: &mut first_answer_relayed,
            current_tool_line: &mut current_tool_line,
            prev_tool_status: &mut prev_tool_status,
            last_tool_name: &mut last_tool_name,
            last_tool_summary: &mut last_tool_summary,
            any_tool_used: &mut any_tool_used,
            has_post_tool_text: &mut has_post_tool_text,
            tmux_last_offset: &mut tmux_last_offset,
            persisted_inflight_baseline: &mut baseline,
            inflight_state: &mut inflight_state,
            bridge_spans: &mut bridge_spans,
            status_panel_generation: &mut status_panel_generation,
            pending_long_running_open_after_state_save:
                &mut pending_long_running_open_after_state_save,
            pending_long_running_retarget_after_state_save:
                &mut pending_long_running_retarget_after_state_save,
            long_running_placeholder_active: &mut long_running_placeholder_active,
            session_row_writer: &mut session_row_writer,
            last_inflight_long_run_heartbeat: &mut last_inflight_long_run_heartbeat,
        },
    )
    .await;
    assert_eq!(
        tick_outcome,
        crate::services::discord::turn_bridge::stream_tick::StreamTickOutcome::Continue,
        "the tick must reach its staging path rather than bail out early",
    );

    let durable = crate::services::discord::inflight::load_inflight_state(
        &ProviderKind::Codex,
        channel.get(),
    )
    .expect("durable row survives the tick");
    assert!(
        durable.any_tool_used && durable.has_post_tool_text,
        "the next real tick must not rewind the watcher's tool flags on the durable row",
    );
    assert_eq!(
        loop_locals_after_fence,
        (true, true),
        "and the mechanism that prevents the rewind is the fence's re-seed",
    );
    assert!(std::sync::Arc::ptr_eq(
        &watcher_delivery_pin
            .as_ref()
            .expect("the real tick writes its detached pin back to caller-owned state")
            .turn_delivered,
        &tick_delivery_pin,
    ));
}

#[cfg(unix)]
use super::super::super::terminal_outcome_delivery::delivery_epilogue_test_support::{
    ReplaceBehaviour, TerminalDeliveryDriver,
};

#[cfg(unix)]
#[tokio::test]
async fn restart_text_in_read_only_turn_does_not_create_handoff() {
    let command = "agentdesk restart-dcserver";
    let output = format!("The runbook documents `{command}`.");
    stream_tool_pairs(
        ProviderKind::Claude,
        [
            (
                "Read",
                serde_json::json!({"file_path":"docs/restart-dcserver.md"}),
                output.clone(),
            ),
            (
                "exec_command",
                serde_json::json!({"cmd": format!("cat guide.md | awk '/{command}/'")}),
                output,
            ),
        ],
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn codex_large_wait_result_finishes_the_streamed_subagent() {
    let provider = ProviderKind::Codex;
    let output =
        serde_json::json!({"status":{"agent-1":{"completed":"x".repeat(9000)}},"timed_out":false})
            .to_string();
    let driver = stream_tool_pairs(
        provider.clone(),
        [
            (
                "spawn_agent",
                serde_json::json!({"message":"inspect"}),
                serde_json::json!({"agent_id":"agent-1"}).to_string(),
            ),
            ("wait_agent", serde_json::json!({"ids":["agent-1"]}), output),
        ],
    )
    .await;
    let live = &driver.shared.ui.placeholder_live_events;
    let channel = ChannelId::new(driver.inflight.channel_id);
    let footer = live
        .render_completion_footer(channel, &provider, "⠸")
        .block
        .unwrap_or_default();
    assert!(
        footer.contains("Subagents") && footer.contains('✓'),
        "{footer}"
    );
    let panel = live.render_status_panel(channel, &provider, 1_700_000_000);
    assert!(!panel.contains("Subagents"), "{panel}");
}

#[cfg(unix)]
async fn stream_tool_pairs(
    provider: ProviderKind,
    pairs: [(&str, serde_json::Value, String); 2],
) -> TerminalDeliveryDriver {
    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
    let mut row = driver.inflight.clone();
    let identity = crate::services::discord::inflight::InflightTurnIdentity::from_state(&row);
    let mut baseline = row.clone();
    let mut expected_message = (row.current_msg_id, row.current_msg_len);
    let mut current_message = MessageId::new(row.current_msg_id);
    let channel = ChannelId::new(row.channel_id);
    let nonce = row.turn_nonce.clone();
    let mut pending_names = Default::default();
    let mut pending_ids = Default::default();
    for (name, input, content) in pairs {
        for message in [
            StreamToolArmMessage::ToolUse {
                name: name.into(),
                input: input.to_string(),
                tool_use_id: Some(name.into()),
            },
            StreamToolArmMessage::ToolResult {
                content,
                is_error: false,
                tool_use_id: Some(name.into()),
            },
        ] {
            let outcome = handle_stream_tool_message(
                message,
                StreamToolArmContext {
                    shared_owned: &driver.shared,
                    gateway: &driver.gateway,
                    channel_id: channel,
                    provider: &provider,
                    adk_session_key: &None,
                    role_binding: &None,
                    single_message_panel_footer_mode: false,
                    footer_owner: crate::services::discord::footer_view_reconciler::CompletionFooterOwner::new(row.user_msg_id, 0),
                    current_msg_id: &mut current_message,
                    captured_nonce: nonce.as_deref(),
                    session_row_released: false,
                },
                StreamToolArmState {
                    state_dirty: &mut false,
                    inflight_state: &mut row,
                    persisted_inflight_baseline: &mut baseline,
                    stream_tick_expected_identity: &identity,
                    expected_current_message: &mut expected_message,
                    current_tool_line: &mut None,
                    prev_tool_status: &mut None,
                    last_tool_name: &mut None,
                    last_tool_summary: &mut None,
                    any_tool_used: &mut false,
                    has_post_tool_text: &mut false,
                    last_assistant_text_line: &mut None,
                    spin_idx: &mut 0,
                    transcript_events: &mut Vec::new(),
                    pending_status_tool_results: &mut pending_names,
                    pending_status_tool_results_by_id: &mut pending_ids,
                    long_running_placeholder_active: &mut None,
                    active_background_child_session_ids: &mut Vec::new(),
                    pending_long_running_open_after_state_save: &mut None,
                    pending_long_running_retarget_after_state_save: &mut None,
                    full_response: &mut String::new(),
                    response_sent_offset: &mut 0,
                    confirmed_offset: &mut 0,
                    status_panel_dirty: &mut false,
                },
            )
            .await;
            assert_eq!(outcome, StreamToolArmOutcome::Continue);
        }
        let notice = driver
            .observations()
            .iter()
            .any(|effect| effect.content.starts_with("♻️ dcserver 재시작 중"));
        assert_eq!((row.restart_mode, notice), (None, false), "{name}");
    }
    driver
}

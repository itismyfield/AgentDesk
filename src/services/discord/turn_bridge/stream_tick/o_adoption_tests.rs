use super::provider_output_guard_tests::CapturingGateway;
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::channel_policy::{Adoption, BodyCheck};
use crate::services::tui_o::cutover::test_override;

const BODY: &str = "ADK-C1A-bridge-tick-body";

/// One real bridge stream tick for a Codex TUI turn whose anchor already exists.
async fn tick(
    channel: ChannelId,
    full_response: &str,
    gateway: Arc<CapturingGateway>,
    done: bool,
) -> InflightTurnState {
    let shared = crate::services::discord::make_shared_data_for_tests();
    tick_with(
        shared,
        channel,
        ("", full_response, 0),
        gateway,
        done,
        false,
    )
    .await
    .0
}

/// The same tick on `shared`, in footer mode or not; returns the turn's inflight state after it
/// and whether the tick released the reader's session-row writer.
async fn tick_with(
    shared: Arc<SharedData>,
    channel: ChannelId,
    (row_body, full_response, sent): (&str, &str, usize),
    gateway: Arc<CapturingGateway>,
    done: bool,
    footer: bool,
) -> (InflightTurnState, bool) {
    let mut inflight_state = InflightTurnState::new(
        ProviderKind::Codex,
        channel.get(),
        Some("adk-c1a".to_string()),
        7_750_011,
        77_010,
        18,
        "prompt".to_string(),
        Some("session".to_string()),
        Some("AgentDesk-codex-c1a-tick".to_string()),
        Some("/tmp/AgentDesk-codex-c1a-tick.jsonl".to_string()),
        None,
        0,
    );
    inflight_state.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    inflight_state.full_response = row_body.to_string();
    crate::services::discord::inflight::save_inflight_state(&inflight_state).expect("seed row");
    let expected =
        crate::services::discord::inflight::InflightTurnIdentity::from_state(&inflight_state);
    let mut baseline = inflight_state.clone();
    let mut expected_current_message = (18, 0);
    let gateway: Arc<dyn TurnGateway> = gateway;
    let mut current_msg_id = crate::services::discord::turn_bridge::current_message_anchor::detached_current_msg_id_from_durable(18);
    let (mut full_response, mut sent, mut confirmed) = (full_response.to_string(), sent, 0);
    let now = tokio::time::Instant::now();
    let (mut dirty, mut panel_dirty, mut refresh, mut panel_edit, mut status_edit) = (
        false,
        false,
        now,
        now,
        now - std::time::Duration::from_secs(60),
    );
    let (mut spin_idx, mut panel_msg_id, mut panel_text) = (0usize, None, String::new());
    let (mut watcher_owns, mut watcher_available, mut pin, mut standby) =
        (false, false, None, false);
    let mut watcher_channel = ChannelId::new(1);
    let (mut frozen, mut candidate, mut created) = (Vec::new(), None, None);
    let (mut last_edit_text, mut first_answer_relayed) = (String::new(), false);
    let (mut tool_line, mut prev_tool, mut tool_name, mut tool_summary) = (None, None, None, None);
    let (mut any_tool_used, mut post_tool_text, mut tmux_offset) = (false, false, None);
    let mut spans = crate::services::discord::turn_bridge::bridge_latency_spans::BridgeLatencySpans::starting_at(
        std::time::Instant::now(),
    );
    let (mut generation, mut open_after, mut retarget_after, mut long_running) =
        (0u64, None, None, None);
    let (mut heartbeat, mut long_run_heartbeat) = (
        crate::services::discord::turn_bridge::session_row_writer::SessionRowWriter::new(),
        std::time::Instant::now(),
    );
    let actor_nonce = baseline.turn_nonce.clone();
    let outcome = run_bridge_stream_tick(
        BridgeStreamTickContext {
            shared_owned: shared.clone(),
            gateway,
            channel_id: channel,
            provider: &ProviderKind::Codex,
            turn_id: "c1a-adoption-tick",
            expected_identity: &expected,
            captured_nonce: actor_nonce.as_deref(),
            status_interval: std::time::Duration::ZERO,
            single_message_panel_footer_mode: footer,
            footer_owner:
                crate::services::discord::footer_view_reconciler::CompletionFooterOwner::new(
                    77_010, 0,
                ),
            status_panel_started_at: 0,
            done,
            dispatch_id: None,
            adk_session_key: None,
            adk_session_name: None,
            adk_session_info: None,
            adk_cwd: None,
            role_binding: None,
            spinner: &["|"],
            live_long_run_heartbeat_interval: std::time::Duration::from_secs(3_600),
        },
        BridgeStreamTickState {
            state_dirty: &mut dirty,
            last_session_panel_lifecycle_refresh: &mut refresh,
            status_panel_dirty: &mut panel_dirty,
            spin_idx: &mut spin_idx,
            last_status_panel_edit: &mut panel_edit,
            last_status_edit: &mut status_edit,
            status_panel_msg_id: &mut panel_msg_id,
            last_status_panel_text: &mut panel_text,
            watcher_owns_assistant_relay: &mut watcher_owns,
            watcher_relay_available_for_turn: &mut watcher_available,
            watcher_delivery_pin: &mut pin,
            standby_relay_owns_output: &mut standby,
            watcher_owner_channel_id: &mut watcher_channel,
            full_response: &mut full_response,
            response_sent_offset: &mut sent,
            bridge_confirmed_response_sent_offset: &mut confirmed,
            streaming_rollover_frozen_msg_ids: &mut frozen,
            current_msg_id: &mut current_msg_id,
            expected_current_message: &mut expected_current_message,
            pending_current_message_candidate: &mut candidate,
            bridge_created_response_placeholder_msg_id: &mut created,
            last_edit_text: &mut last_edit_text,
            first_answer_relayed: &mut first_answer_relayed,
            current_tool_line: &mut tool_line,
            prev_tool_status: &mut prev_tool,
            last_tool_name: &mut tool_name,
            last_tool_summary: &mut tool_summary,
            any_tool_used: &mut any_tool_used,
            has_post_tool_text: &mut post_tool_text,
            tmux_last_offset: &mut tmux_offset,
            persisted_inflight_baseline: &mut baseline,
            inflight_state: &mut inflight_state,
            bridge_spans: &mut spans,
            status_panel_generation: &mut generation,
            pending_long_running_open_after_state_save: &mut open_after,
            pending_long_running_retarget_after_state_save: &mut retarget_after,
            long_running_placeholder_active: &mut long_running,
            session_row_writer: &mut heartbeat,
            last_inflight_long_run_heartbeat: &mut long_run_heartbeat,
        },
    )
    .await;
    assert_eq!(outcome, StreamTickOutcome::Continue);
    (inflight_state, heartbeat.released())
}

/// A tick that streams no body (no unsent visible text, or a done tick that leaves the answer to
/// the terminal delivery) leaves a pending adoption; the tick that streams one ends it first.
#[tokio::test(flavor = "current_thread")]
async fn only_a_tick_that_streams_a_body_ends_a_pending_adoption() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let channel = ChannelId::new(42_593_310);
    let _candidates =
        test_override::force_candidates(&[(channel.get(), RuntimeHandoffKind::CodexTui)]);
    let check = BodyCheck::watch(channel.get(), BODY);
    let gateway = || {
        Arc::new(CapturingGateway {
            check: Some(check.clone()),
            ..Default::default()
        })
    };

    for (unsent, done) in [("", false), (" \n", false), (BODY, true)] {
        let quiet = gateway();
        tick(channel, unsent, quiet.clone(), done).await;
        assert!(
            quiet
                .edits
                .lock()
                .unwrap()
                .iter()
                .all(|edit| !edit.contains(BODY))
        );
        check.assert_settled();
        assert_eq!(check.adoption(), Adoption::Pending, "{unsent:?}");
    }

    let body = gateway();
    let state = tick(channel, BODY, body.clone(), false).await;
    check.assert_settled();
    let edits = body.edits.lock().unwrap().clone();
    let shown: Vec<_> = edits.iter().filter(|edit| edit.contains(BODY)).collect();
    assert_eq!(shown.len(), 1, "{edits:?}");
    assert_eq!(state.request_owner_user_id, 7_750_011);
}

/// A footer-mode shared state whose live panel saw `Bash` start in `channel`.
fn panel_with_last_tool(channel: ChannelId) -> Arc<SharedData> {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let events = crate::services::discord::placeholder_live_events::status_events_from_tool_use(
        "Bash",
        r#"{"command":"cargo test"}"#,
    );
    shared
        .ui
        .placeholder_live_events
        .push_status_events(channel, events);
    shared
}

#[tokio::test(flavor = "current_thread")]
async fn o_cut_persists_response_offset_on_a_utf8_boundary() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let _o = test_override::force_channels(&[
        (42_593_311, RuntimeHandoffKind::CodexTui),
        (42_593_312, RuntimeHandoffKind::CodexTui),
    ]);
    for (channel, detached_body, detached_offset) in
        [(42_593_311, "é", "éx".len()), (42_593_312, "éx", 1)]
    {
        let channel = ChannelId::new(channel);
        let gateway = Arc::new(CapturingGateway {
            direct: true,
            ..Default::default()
        });
        tick_with(
            panel_with_last_tool(channel),
            channel,
            ("é", detached_body, detached_offset),
            gateway,
            false,
            true,
        )
        .await;
        let row = crate::services::discord::inflight::load_inflight_state(
            &ProviderKind::Codex,
            channel.get(),
        )
        .expect("row after stream tick");
        assert_eq!(row.full_response, detached_body);
        assert!(row.response_sent_offset <= row.full_response.len());
        assert!(row.full_response.is_char_boundary(row.response_sent_offset));
        assert_eq!(row.response_sent_offset, row.full_response.len());
    }
}

/// O-owned body bytes leave the Legacy placeholder untouched after status retirement.
/// Its anchor identity stays stable even when O has posted below it.
#[tokio::test(flavor = "current_thread")]
async fn o_channel_panel_shows_the_last_tool_in_place_even_below_o_posts() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let (channel, posted) = (ChannelId::new(42_593_320), ChannelId::new(42_593_321));
    let _o = test_override::force_channels(&[
        (channel.get(), RuntimeHandoffKind::CodexTui),
        (posted.get(), RuntimeHandoffKind::CodexTui),
    ]);
    crate::services::tui_o::writer::deliver::note_posted_for_tests(posted.get(), 50);
    for channel in [channel, posted] {
        let gateway = Arc::new(CapturingGateway {
            send_id: 60,
            direct: true,
            ..Default::default()
        });
        let shared = panel_with_last_tool(channel);
        let footer = crate::services::discord::turn_bridge::single_message_footer::bridge_single_message_panel_footer_enabled();
        let (state, _) = tick_with(
            shared,
            channel,
            ("", BODY, 0),
            gateway.clone(),
            false,
            footer,
        )
        .await;
        let edits = gateway.edits.lock().unwrap().clone();
        assert!(
            edits.is_empty(),
            "retired O footer makes no legacy panel PATCH: {edits:?}"
        );
        assert_eq!(state.response_sent_offset, BODY.len());
        assert!(
            gateway.sends.lock().unwrap().is_empty() && gateway.deletes.lock().unwrap().is_empty()
        );
        assert_eq!(state.current_msg_id, 18);
    }
}

/// A terminal tick also leaves O's Legacy placeholder untouched after status retirement.
/// O still owns and consumes the full body range.
#[tokio::test(flavor = "current_thread")]
async fn a_last_tick_tool_is_edited_into_the_panel_below_o_posts() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let channel = ChannelId::new(42_593_325);
    let _o = test_override::force_channels(&[(channel.get(), RuntimeHandoffKind::CodexTui)]);
    crate::services::tui_o::writer::deliver::note_posted_for_tests(channel.get(), 50);
    let gateway = Arc::new(CapturingGateway {
        send_id: 60,
        direct: true,
        ..Default::default()
    });
    let shared = panel_with_last_tool(channel);
    let footer = crate::services::discord::turn_bridge::single_message_footer::bridge_single_message_panel_footer_enabled();
    let (state, _) = tick_with(
        shared,
        channel,
        ("", BODY, 0),
        gateway.clone(),
        true,
        footer,
    )
    .await;
    let edits = gateway.edits.lock().unwrap().clone();
    assert!(
        edits.is_empty(),
        "retired O footer makes no legacy panel PATCH: {edits:?}"
    );
    assert_eq!(state.response_sent_offset, BODY.len());
    assert!(gateway.sends.lock().unwrap().is_empty() && gateway.deletes.lock().unwrap().is_empty());
    assert_eq!(state.current_msg_id, 18);
}

/// A channel O does not own never moves its placeholder below O's posts.
#[tokio::test(flavor = "current_thread")]
async fn legacy_channel_placeholder_is_never_moved() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let channel = ChannelId::new(42_593_330);
    let _legacy = test_override::force_channels(&[]);
    crate::services::tui_o::writer::deliver::note_posted_for_tests(channel.get(), 50);
    let gateway = Arc::new(CapturingGateway {
        send_id: 60,
        direct: true,
        ..Default::default()
    });
    let shared = panel_with_last_tool(channel);
    let (state, _) = tick_with(shared, channel, ("", "", 0), gateway.clone(), false, true).await;
    assert!(gateway.sends.lock().unwrap().is_empty() && gateway.deletes.lock().unwrap().is_empty());
    assert_eq!(state.current_msg_id, 18);
}

/// A row cleared while the O panel edit runs is first seen by the tick's dirty flush; that
/// RowAbsent alone releases the reader's session-row writer, so this tick sends no heartbeat.
#[tokio::test(flavor = "current_thread")]
async fn a_dirty_flush_that_finds_the_owned_row_gone_releases_the_writer() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let channel = ChannelId::new(42_593_340);
    let _o = test_override::force_channels(&[(channel.get(), RuntimeHandoffKind::CodexTui)]);
    let gateway = Arc::new(CapturingGateway {
        direct: true,
        clear_row_on_edit: Some((ProviderKind::Codex, channel.get())),
        ..Default::default()
    });
    let shared = panel_with_last_tool(channel);
    let (_, released) =
        tick_with(shared, channel, ("", BODY, 0), gateway.clone(), false, true).await;
    assert!(
        !gateway.edits.lock().unwrap().is_empty(),
        "the O panel edit ran"
    );
    assert!(released, "the dirty flush's RowAbsent released the writer");
}

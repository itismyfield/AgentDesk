use super::*;

fn state_for_matched_session(
    provider: ProviderKind,
    tmux_session_name: &str,
    output_path: &str,
) -> crate::services::discord::inflight::InflightTurnState {
    let mut state: crate::services::discord::inflight::InflightTurnState =
        serde_json::from_value(serde_json::json!({
            "version": 9,
            "provider": provider.as_str(),
            "channel_id": 42,
            "channel_name": "relay-test",
            "watcher_owner_channel_id": 42,
            "logical_channel_id": 42,
            "request_owner_user_id": 7,
            "user_msg_id": 9001,
            "finalizer_turn_id": 9001,
            "current_msg_id": 9002,
            "current_msg_len": 0,
            "user_text": "typed over ssh",
            "source": "text",
            "session_id": "session-1",
            "tmux_session_name": tmux_session_name,
            "output_path": output_path,
            "input_fifo_path": "/tmp/input.fifo",
            "runtime_kind": "legacy_tmux_wrapper",
            "last_offset": 0,
            "turn_start_offset": 0,
            "full_response": "",
            "response_sent_offset": 0,
            "started_at": "2026-07-02 00:00:00",
            "updated_at": "2026-07-02 00:00:00",
            "born_generation": 0
        }))
        .expect("deserialize test inflight");
    state.turn_source = crate::services::discord::inflight::TurnSource::ExternalInput;
    state.runtime_kind = Some(match provider {
        ProviderKind::Claude => crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        ProviderKind::Codex => crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        _ => crate::services::agent_protocol::RuntimeHandoffKind::ProcessBackend,
    });
    state
}

fn write_jsonl(lines: &[&str]) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().expect("temp jsonl");
    std::fs::write(file.path(), lines.join("\n")).expect("write jsonl");
    file
}

#[test]
fn issue_3268_handoff_done_signal_is_not_suppressed_by_busy_observation() {
    let file = write_jsonl(&[r#"{"type":"result","result":"done","session_id":"s"}"#]);
    let tmux_session_name = "AgentDesk-claude-stale-handoff-3268";
    let mut state = state_for_matched_session(
        ProviderKind::Claude,
        tmux_session_name,
        &file.path().display().to_string(),
    );
    state.current_msg_id = state.user_msg_id + 1;
    state.status_message_id = Some(state.current_msg_id + 1);
    state.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);

    assert!(
        jsonl_terminal_can_confirm_completion(Some(&state)),
        "watcher-owned handoff shape is allowed to observe the strict JSONL terminator"
    );
    assert_eq!(
        matched_session_completion_signal(&ProviderKind::Claude, Some(&state), tmux_session_name),
        Some(crate::services::discord::turn_finalizer::CompletionSignal::Done)
    );
    assert!(
        TuiCompletionGateOutcome::BusyObserved.should_emit_completion(),
        "#3268: a busy/stale handoff observation must not strand a completed turn"
    );
}

#[test]
fn issue_3540_rotation_misdetect_cannot_suppress_strict_done_completion() {
    let file = write_jsonl(&[r#"{"type":"result","result":"done","session_id":"s"}"#]);
    let tmux_session_name = "AgentDesk-claude-rotation-3540";
    let mut state = state_for_matched_session(
        ProviderKind::Claude,
        tmux_session_name,
        &file.path().display().to_string(),
    );
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    state.current_msg_id = state.user_msg_id + 1;
    state.status_message_id = Some(state.current_msg_id + 1);
    state.turn_start_offset = Some(8192);
    state.last_offset = 8192;

    assert!(
        !jsonl_terminal_can_confirm_completion(Some(&state)),
        "the local gate observation may still be unable to prove the rotated/racy offset shape"
    );
    assert_eq!(
        matched_session_completion_signal(&ProviderKind::Claude, Some(&state), tmux_session_name),
        Some(crate::services::discord::turn_finalizer::CompletionSignal::Done),
        "FinalizeAuthority reads the provider terminator directly"
    );
    assert!(
        TuiCompletionGateOutcome::BusyObserved.should_emit_completion(),
        "#3540: rotated/racy scrape state is observability only after strict Done"
    );
}

#[test]
fn relay_ownership_only_turn_cannot_confirm_idle_via_tui_completion_gate() {
    let file = tempfile::NamedTempFile::new().expect("temp jsonl");
    std::fs::write(
        file.path(),
        r#"{"type":"result","result":"done","session_id":"s"}"#,
    )
    .expect("write jsonl");
    let tmux_session_name = "AgentDesk-claude-relay-only";
    let mut state = state_for_matched_session(
        ProviderKind::Claude,
        tmux_session_name,
        &file.path().display().to_string(),
    );
    state.channel_id = 4_018_001;
    state.current_msg_id = state.user_msg_id + 1;
    state.status_message_id = Some(state.current_msg_id + 1);
    state.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);
    state.relay_ownership_only = true;

    assert!(
        inflight_skips_tui_completion_observation(Some(&state)),
        "relay-only synthetic rows skip the observation path owned by bridge/sink relay"
    );
    assert!(
        !jsonl_terminal_can_confirm_completion(Some(&state)),
        "relay-only synthetic rows must not use matched JSONL idle as terminal completion evidence"
    );
    assert!(
        TuiCompletionGateOutcome::NotGated.should_emit_completion(),
        "relay-only synthetic rows must not create completion suppression"
    );
}

#[test]
fn jsonl_terminal_completion_accepts_watcher_owned_external_zero_message_claim() {
    let mut state = state_for_matched_session(
        ProviderKind::Claude,
        "AgentDesk-claude-watcher-external",
        "/tmp/watcher-external.jsonl",
    );
    state.user_msg_id = 0;
    state.current_msg_id = 0;
    state.rebind_origin = false;
    state.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);

    assert!(
        jsonl_terminal_can_confirm_completion(Some(&state)),
        "watcher-owned external pane claims should not need rebind_origin to finish cleanup"
    );
}

#[test]
fn session_bound_terminal_delivery_delegation_uses_inflight_shape() {
    let tmux_session_name = "AgentDesk-claude-session-bound";
    let mut state =
        state_for_matched_session(ProviderKind::Claude, tmux_session_name, "/tmp/out.jsonl");
    state.rebind_origin = true;
    state.user_msg_id = 0;
    state.current_msg_id = 0;

    assert!(session_bound_relay_should_own_terminal_delivery(
        true,
        true,
        true,
        Some(tmux_session_name),
        Some(&state),
        tmux_session_name,
    ));
    assert!(!session_bound_relay_should_own_terminal_delivery(
        false,
        true,
        true,
        Some(tmux_session_name),
        Some(&state),
        tmux_session_name,
    ));
    assert!(!session_bound_relay_should_own_terminal_delivery(
        true,
        false,
        true,
        Some(tmux_session_name),
        Some(&state),
        tmux_session_name,
    ));
    assert!(!session_bound_relay_should_own_terminal_delivery(
        true,
        true,
        false,
        Some(tmux_session_name),
        Some(&state),
        tmux_session_name,
    ));
    assert!(!session_bound_relay_should_own_terminal_delivery(
        true,
        true,
        true,
        Some("AgentDesk-claude-other"),
        Some(&state),
        tmux_session_name,
    ));
    assert!(
        session_bound_relay_should_own_terminal_delivery(
            true,
            true,
            true,
            Some(tmux_session_name),
            None,
            tmux_session_name,
        ),
        "matched session binding is enough for session relay ownership; inflight only selects edit metadata"
    );

    state.rebind_origin = false;
    state.user_msg_id = 9001;
    state.current_msg_id = 9001;
    assert!(
        !session_bound_relay_should_own_terminal_delivery(
            true,
            true,
            true,
            Some(tmux_session_name),
            Some(&state),
            tmux_session_name,
        ),
        "bridge-owned inflight remains on legacy/bridge delivery instead of the session relay sink"
    );
}

#[tokio::test]
async fn session_bound_relay_ack_success_commits_and_failure_outcomes_do_not() {
    let metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    let target = SessionBoundRelayAckTarget {
        metrics: metrics.clone(),
        sequence: 7,
        turn_start_offset: None,
    };
    assert_eq!(
        wait_for_session_bound_relay_delivery_ack(
            Some(&target),
            std::time::Duration::from_millis(1),
        )
        .await,
        SessionBoundRelayAckOutcome::TimedOut
    );

    metrics.record_sink_error_sequence_for_test(7);
    assert_eq!(
        session_bound_relay_ack_snapshot_outcome(Some(&target)),
        Some(SessionBoundRelayAckOutcome::SinkError)
    );

    let dropped_metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    let dropped_target = SessionBoundRelayAckTarget {
        metrics: dropped_metrics.clone(),
        sequence: 9,
        turn_start_offset: None,
    };
    dropped_metrics.record_dropped_sequence_for_test(9);
    assert_eq!(
        session_bound_relay_ack_snapshot_outcome(Some(&dropped_target)),
        Some(SessionBoundRelayAckOutcome::Dropped)
    );

    let skipped_metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    let skipped_target = SessionBoundRelayAckTarget {
        metrics: skipped_metrics.clone(),
        sequence: 11,
        turn_start_offset: None,
    };
    skipped_metrics.record_terminal_skipped_sequence_for_test(11);
    assert_eq!(
        session_bound_relay_ack_snapshot_outcome(Some(&skipped_target)),
        Some(SessionBoundRelayAckOutcome::NotDelivered)
    );

    let delivered_metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    let delivered_target = SessionBoundRelayAckTarget {
        metrics: delivered_metrics.clone(),
        sequence: 3,
        turn_start_offset: None,
    };
    delivered_metrics.record_delivered_sequence_for_test(3);
    assert_eq!(
        wait_for_session_bound_relay_delivery_ack(
            Some(&delivered_target),
            std::time::Duration::from_millis(1),
        )
        .await,
        SessionBoundRelayAckOutcome::TimedOut,
        "frame delivery ack alone must not count as terminal Discord commit"
    );
    delivered_metrics.record_terminal_committed_sequence_for_test(3);
    delivered_metrics.record_sink_error_sequence_for_test(4);
    assert_eq!(
        wait_for_session_bound_relay_delivery_ack(
            Some(&delivered_target),
            std::time::Duration::from_millis(1),
        )
        .await,
        SessionBoundRelayAckOutcome::Delivered
    );
    assert_eq!(
        wait_for_session_bound_relay_delivery_ack(None, std::time::Duration::from_millis(1)).await,
        SessionBoundRelayAckOutcome::MissingTarget
    );
}

// #3041 P1-3 R5 (per-sequence terminal-ACK correlation): turn A (seq N) was
// NOT delivered, turn B's tail (seq N+1) delivered in the same chunk. A's ACK
// must resolve on A's OWN sequence → NotDelivered (so the watcher reconciles /
// SendFull → A delivered, no black-hole), NOT Delivered from B bumping the
// committed high-water-mark to N+1. B's ACK at its own sequence → Delivered.
#[test]
fn session_bound_relay_ack_is_per_sequence_not_high_water_mark() {
    let metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    // A at seq N=5 skipped, B at seq N+1=6 committed (higher → bumps HWM).
    metrics.record_terminal_skipped_sequence_for_test(5);
    metrics.record_terminal_committed_sequence_for_test(6);

    let a_target = SessionBoundRelayAckTarget {
        metrics: metrics.clone(),
        sequence: 5,
        turn_start_offset: None,
    };
    assert_eq!(
        session_bound_relay_ack_snapshot_outcome(Some(&a_target)),
        Some(SessionBoundRelayAckOutcome::NotDelivered),
        "A's ACK reads A's own seq-5 outcome (NotDelivered), not B's delivered HWM"
    );

    let b_target = SessionBoundRelayAckTarget {
        metrics: metrics.clone(),
        sequence: 6,
        turn_start_offset: None,
    };
    assert_eq!(
        session_bound_relay_ack_snapshot_outcome(Some(&b_target)),
        Some(SessionBoundRelayAckOutcome::Delivered),
        "B's ACK reads its own seq-6 committed outcome"
    );
}

// #3041 P1-3 (codex P1-3 R7): the forward of a result-bearing physical chunk that
// ALSO carries a trailing later-turn tail MUST surface the turn-boundary signal
// (`trailing_turn_follows = true`) while still keeping the TERMINAL frame's ack as
// the wait target. A single-turn forward (no tail) must NOT raise the signal. This
// is the primitive the watcher latches to reset the stored ack at the boundary.
#[tokio::test]
async fn split_terminal_forward_signals_trailing_turn_and_keeps_terminal_ack() {
    use crate::services::cluster::session_matcher::MatchedChannel;
    use crate::services::cluster::session_matcher::expected_rollout_path_for;
    use crate::services::cluster::stream_relay::{
        DiscardSink, RelaySink, TerminalCommitFence, spawn_stream_relay,
    };
    use crate::services::provider::ProviderKind;

    let session = ProviderKind::Claude.build_tmux_session_name("c-r7-split");
    let matched = MatchedChannel {
        channel_id: "c-r7-split".to_string(),
        agent_id: "a-r7-split".to_string(),
        provider: ProviderKind::Claude,
        expected_session_name: session.clone(),
        expected_rollout_path: expected_rollout_path_for(&session),
    };
    let registry = std::sync::Arc::new(
        crate::services::cluster::relay_producer_registry::RelayProducerRegistry::new(),
    );
    let sink: std::sync::Arc<dyn RelaySink> = std::sync::Arc::new(DiscardSink);
    let handle = spawn_stream_relay(matched.clone(), sink);
    registry.register(session.clone(), handle.producer());
    let mut cached = None;

    // Turn A's result + turn B's first bytes in ONE physical chunk. After the
    // parse, `all_data` holds turn B's bytes → leftover_len = turn_b.len().
    let turn_a = "{\"type\":\"result\",\"result\":\"A done\"}\n";
    let turn_b = "{\"type\":\"assistant\",\"message\":{\"content\":[]}}\n";
    let combined = format!("{turn_a}{turn_b}");
    let fence = TerminalCommitFence {
        consumed_end: 240,
        turn_user_msg_id: 0,
        turn_started_at: "12:00:00".to_string(),
        // A's pinned identity — the SAME offset the watcher carry helper keys on.
        turn_start_offset: Some(100),
    };
    let split_forward = forward_terminal_chunk_with_trailing_to_supervisor_relay(
        &session,
        &combined,
        turn_b.len(),
        &registry,
        &mut cached,
        fence.clone(),
        77,
    );
    assert!(
        split_forward.trailing_turn_follows,
        "a result+next-turn split must signal that a later turn follows (R7 \
             turn-boundary)"
    );
    assert!(
        split_forward.ack_target.is_some(),
        "the split still waits on the TERMINAL frame's ack (turn A's delivery)"
    );
    assert_eq!(
        split_forward
            .ack_target
            .as_ref()
            .and_then(|ack| ack.turn_start_offset),
        Some(100),
        "the kept ack is bound to turn A's pinned offset"
    );
    let terminal_sequence = split_forward
        .ack_target
        .as_ref()
        .map(|ack| ack.sequence)
        .expect("split terminal forward has terminal sequence");
    assert_eq!(
        split_forward.first_forwarded_sequence,
        Some(terminal_sequence),
        "the current turn keeps the terminal frame as its first forwarded sequence"
    );
    assert_eq!(
        split_forward.trailing_first_forwarded_sequence,
        Some(terminal_sequence + 1),
        "the later turn tail carries its own first forwarded sequence"
    );

    // A single complete turn (no trailing tail) must NOT raise the signal.
    let single_forward = forward_terminal_chunk_with_trailing_to_supervisor_relay(
        &session,
        turn_a,
        0,
        &registry,
        &mut cached,
        fence,
        77,
    );
    assert!(
        !single_forward.trailing_turn_follows,
        "a single-turn terminal forward never crosses a turn boundary"
    );
    registry.deregister(&session);
    let _ = handle;
}

// #3041 P1-3 (codex P1-3 R7): END-TO-END boundary semantics. The R6 carry helper
// ALONE still black-holes turn B when `turn_identity_for_panel` is STILL pinned to
// A's offset on B's pass (B's inflight not yet established): the carry KEEPS A's
// ack, and A's `Delivered` falsely satisfies B's ACK. R7 closes this by RESETTING
// the stored ack to `None` at A's split boundary AFTER A consumes its own ack —
// independent of whether the pinned identity refreshed. This test models that exact
// sequence: A's split signals the boundary → reset → B (even with A's stale pinned
// offset) starts with NO inherited ack → MissingTarget → §3.2 reconcile → B NOT
// black-holed even though A reported Delivered and B's tail was skipped/dropped.
#[test]
fn split_boundary_reset_prevents_later_turn_inheriting_finished_turn_ack() {
    let metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    // A's terminal frame ack (seq 5), pinned to A's turn_start_offset = 100.
    let a_ack = SessionBoundRelayAckTarget {
        metrics: metrics.clone(),
        sequence: 5,
        turn_start_offset: Some(100),
    };

    // A's pass forwards the split (result(A) + tail(B)) → the carry helper adopts
    // A's fresh terminal ack (A's own delivery resolves correctly on A's ack).
    let mut stored = carry_session_bound_ack_for_turn(None, Some(a_ack.clone()), Some(100));
    assert_eq!(
        stored.as_ref().map(|ack| ack.sequence),
        Some(5),
        "A's own delivery still uses A's ack (no spurious reset mid-A)"
    );

    // The split signalled a trailing turn. AFTER A's terminal block consumes A's
    // ack, the watcher resets the stored ack at the boundary (the R7 fix).
    let split_trailing_turn_follows = true;
    if split_trailing_turn_follows {
        stored = None;
    }

    // B's pass: `turn_identity_for_panel` is STILL pinned to A's offset (100) —
    // the exact R7 condition the R6 carry helper could NOT fix. B's deferred
    // forward produced NO fresh ack (B's tail was already mirrored, or skipped /
    // dropped on the failure path). WITHOUT the reset, the carry helper would KEEP
    // A's seq-5 ack here (same pinned offset) → black-hole. WITH the reset, the
    // stored ack is already `None`, so B reconciles.
    let carried_for_b = carry_session_bound_ack_for_turn(stored, None, Some(100));
    assert!(
        carried_for_b.is_none(),
        "after A's split boundary reset, turn B NEVER inherits A's finished ack — \
             even with `turn_identity_for_panel` STILL pinned to A's offset → B reads \
             MissingTarget → §3.2 reconcile (SendFull/Skip) → B not black-holed"
    );

    // Contrast: WITHOUT the boundary reset (pre-R7), the very same B pass with A's
    // stale pinned offset would KEEP A's ack — the regression R7 fixes.
    let without_reset = carry_session_bound_ack_for_turn(Some(a_ack.clone()), None, Some(100));
    assert_eq!(
        without_reset.map(|ack| ack.sequence),
        Some(5),
        "documents the R7 regression the boundary reset closes: the carry helper \
             alone keeps A's ack when the pinned offset is still A's"
    );
}

#[test]
fn session_bound_full_body_fallback_uses_ordered_chunks_for_long_placeholder_response() {
    let body = format!(
        "[E2E:E15:BEGIN]\n{}\n[E2E:E15:MID]\n{}\n[E2E:E15:END]",
        "E15-LINE-010\n".repeat(90),
        "E15-LINE-150\n".repeat(90)
    );

    assert!(body.len() > crate::domain::message_split::DISCORD_MSG_LIMIT);
    assert!(watcher_should_send_ordered_new_chunks_for_terminal_fallback(true, &body));
    assert!(!watcher_should_send_ordered_new_chunks_for_terminal_fallback(false, &body));
    assert!(
        !watcher_should_send_ordered_new_chunks_for_terminal_fallback(
            true,
            "E15-LINE-150\n[E2E:E15:END]"
        )
    );
}

#[test]
fn frame_accepted_without_terminal_commit_uses_watcher_direct_fallback() {
    // Owner present: a non-Delivered ACK keeps the watcher-direct fallback.
    assert!(watcher_should_direct_send_after_session_bound_ack(
        true,
        SessionBoundRelayAckOutcome::TimedOut,
        true
    ));
    assert!(watcher_should_direct_send_after_session_bound_ack(
        true,
        SessionBoundRelayAckOutcome::NotDelivered,
        true
    ));
    assert!(watcher_should_direct_send_after_session_bound_ack(
        true,
        SessionBoundRelayAckOutcome::MissingTarget,
        true
    ));
    assert!(!watcher_should_direct_send_after_session_bound_ack(
        true,
        SessionBoundRelayAckOutcome::Delivered,
        true
    ));
    // #3041 P1-5: an ownerless `TimedOut` now ALSO returns true (intends a
    // re-send) — the gate is the precondition only; the §3.2 committed-offset
    // reconciliation at the call site decides Skip vs Full. (Previously #3042
    // blanket-suppressed this to false.)
    assert!(watcher_should_direct_send_after_session_bound_ack(
        true,
        SessionBoundRelayAckOutcome::TimedOut,
        false
    ));
    // should_direct_send=false still gates the precondition off regardless of
    // owner presence.
    assert!(!watcher_should_direct_send_after_session_bound_ack(
        false,
        SessionBoundRelayAckOutcome::TimedOut,
        true
    ));
}

// #3041 P1-3 codex BLOCKER 2: the sink-delegated terminal delivery is
// ALL-OR-NOTHING — the sink advances `confirmed_end_offset` to the FULL `end`
// on ONE confirmed post, or not at all. So for the sink-delegated path the
// reconciliation only ever sees committed == end (delivered → Skip) or
// committed == start (not delivered → Full); it NEVER sees a partial
// `start < committed < end`. This pins that no SendSuffix is reachable on the
// delegated path, and that committed<end ALWAYS re-sends the full body (no
// black-hole). The watcher response-text path never derives a suffix from the
// unrelated `response_sent_offset`.
#[test]
fn sink_delegated_path_is_all_or_nothing_skip_or_full_never_suffix() {
    let start = 100u64;
    let end = 356u64; // full consumed-terminal end after an all-or-nothing post

    // Delivered: the sink committed the FULL range → committed == end → Skip.
    assert_eq!(
        watcher_terminal_resend_action(end, start, end),
        WatcherTerminalResendAction::SkipAlreadyCommitted,
        "all-or-nothing delivered → committed==end → Skip (no duplicate, failure-mode-①)"
    );

    // Not delivered: the sink did NOT post → committed stays at the prior
    // turn's end (<= start) → committed < end → SendFull (no black-hole).
    assert_eq!(
        watcher_terminal_resend_action(start, start, end),
        WatcherTerminalResendAction::SendFull,
        "all-or-nothing not-delivered → committed<=start → SendFull (no black-hole)"
    );

    // No reachable input on the delegated path yields SendSuffix — the variant
    // does not exist. Even an (unreachable) partial value re-sends FULL, not a
    // mis-offset suffix.
    for committed in [start + 1, (start + end) / 2, end - 1] {
        assert_eq!(
            watcher_terminal_resend_action(committed, start, end),
            WatcherTerminalResendAction::SendFull,
            "committed<end must SendFull (no suffix, no mis-offset slice, no black-hole)"
        );
    }
}

fn unprocessed_tail_after_first_terminal(batch: &str) -> String {
    let mut buffer = batch.to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();
    let outcome =
        process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);
    assert!(
        outcome.found_result,
        "fixture must contain a terminal event"
    );
    buffer
}

#[test]
fn silent_turn_suppression_watermark_stops_before_co_read_followup_turn() {
    let silent_turn = "{\"type\":\"result\",\"result\":\"silent A done\"}\n";
    let followup_turn = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"visible B\"}]}}\n",
        "{\"type\":\"result\",\"result\":\"visible B\"}\n",
    );
    let batch_start = 10_000u64;
    let current_offset = batch_start + (silent_turn.len() + followup_turn.len()) as u64;
    let followup_start = batch_start + silent_turn.len() as u64;
    let all_data = unprocessed_tail_after_first_terminal(&format!("{silent_turn}{followup_turn}"));
    assert_eq!(all_data, followup_turn);

    let confirmed_end = suppressed_terminal_confirmed_end(current_offset, &all_data);
    assert_eq!(
        confirmed_end, followup_start,
        "silent-turn suppression must consume only turn A and leave turn B's tail uncommitted"
    );
    assert_eq!(
        watcher_terminal_resend_action(confirmed_end, followup_start, current_offset),
        WatcherTerminalResendAction::SendFull,
        "turn B remains uncovered and is sent normally on its pass"
    );
    assert_eq!(
        watcher_terminal_resend_action(current_offset, followup_start, current_offset),
        WatcherTerminalResendAction::SkipAlreadyCommitted,
        "document the regression: advancing to raw batch end would falsely skip turn B"
    );
}

#[test]
fn jsonl_terminal_completion_accepts_session_bound_watcher_owned_placeholder() {
    let mut state = state_for_matched_session(
        ProviderKind::Claude,
        "AgentDesk-claude-watcher-owned",
        "/tmp/watcher-owned.jsonl",
    );
    state.current_msg_id = state.user_msg_id + 1;
    state.status_message_id = Some(state.current_msg_id + 1);
    state.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);

    assert!(
        jsonl_terminal_can_confirm_completion(Some(&state)),
        "session-bound watcher-owned terminal envelopes should finish cleanup even with a placeholder/status panel"
    );
}

#[test]
fn session_bound_direct_fallback_selects_full_provider_body_over_tail_suffix() {
    let body = format!(
        "[E2E:E15:BEGIN]\n{}\n[E2E:E15:MID]\n{}\n[E2E:E15:END]",
        (1..=149)
            .map(|n| format!("E15-LINE-{n:03}\n"))
            .collect::<String>(),
        (150..=160)
            .map(|n| format!("E15-LINE-{n:03}\n"))
            .collect::<String>()
    );
    let tail_offset = body.find("E15-LINE-150").expect("tail marker");

    let ordinary_watcher_suffix =
        watcher_terminal_response_for_direct_send(&body, tail_offset, false);
    assert!(!ordinary_watcher_suffix.contains("[E2E:E15:BEGIN]"));
    assert!(ordinary_watcher_suffix.contains("E15-LINE-150"));
    assert!(ordinary_watcher_suffix.contains("[E2E:E15:END]"));

    let session_bound_fallback =
        watcher_terminal_response_for_direct_send(&body, tail_offset, true);
    assert!(session_bound_fallback.contains("[E2E:E15:BEGIN]"));
    assert!(session_bound_fallback.contains("[E2E:E15:MID]"));
    assert!(session_bound_fallback.contains("E15-LINE-150"));
    assert!(session_bound_fallback.contains("[E2E:E15:END]"));
    assert_eq!(session_bound_fallback, body);
}

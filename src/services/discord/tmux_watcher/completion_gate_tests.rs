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

// #3041 P1-3 R6: a single physical chunk holds `result(A) + assistant(B) +
// result(B)`. Turn A rides a TERMINAL frame (ack = A.seq, bound to A's pinned
// `turn_start_offset`); turn B completes ENTIRELY inside the split tail whose
// non-terminal frame sequence is DISCARDED. On B's processing pass the deferred
// forward emits NO frame (the leftover decoded text is empty) → NO fresh ack.
// B must NOT inherit A's stale ack: with B's own pinned identity, the carry
// helper resets the stored ack to `None` so B reconciles (None → MissingTarget
// → §3.2 committed-offset reconcile → SendFull/Skip) and is NEVER black-holed,
// even though A reported Delivered on A's own sequence.
#[test]
fn new_turn_does_not_inherit_finished_turn_stale_ack_target() {
    let metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    // A's terminal frame (seq 5) bound to A's pinned turn_start_offset = 100.
    let a_ack = SessionBoundRelayAckTarget {
        metrics: metrics.clone(),
        sequence: 5,
        turn_start_offset: Some(100),
    };

    // B's processing pass: pinned identity is B's turn (turn_start_offset = 240,
    // the leftover/result(B) range), and the deferred forward produced NO fresh
    // ack (B's tail frame sequence was discarded). The stored ack still holds
    // A's seq-5 target. Carrying it forward for B must RESET to None.
    let carried = carry_session_bound_ack_for_turn(Some(a_ack.clone()), None, Some(240));
    assert!(
        carried.is_none(),
        "a NEW turn (different pinned turn_start_offset) with no fresh ack must \
             NOT inherit the finished turn's stale ack_target → reconcile, no black-hole"
    );

    // Sanity: the same turn (A's own later non-terminal pass) keeps A's ack so a
    // legitimately-set terminal ack is not clobbered within the SAME turn.
    let same_turn = carry_session_bound_ack_for_turn(Some(a_ack.clone()), None, Some(100));
    assert_eq!(
        same_turn.map(|ack| ack.sequence),
        Some(5),
        "an ack set earlier in THIS turn survives a later non-terminal pass"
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

// #3041 P1-3 (Part b, §3.2): the watcher's terminal re-send reconciliation
// against the committed offset authority — REPLACING the blind re-send. These
// assert the exact 2-way skip/full decision so the failure-mode-① skip (no
// duplicate) and the black-hole guard (full still sent on committed<end) are
// pinned. codex BLOCKER 2: there is no SendSuffix for the watcher response-text
// path (coordinate mismatch + all-or-nothing sink) — `committed < end` always
// re-sends the FULL response (no black-hole, no mis-offset slice).
#[test]
fn watcher_terminal_resend_skips_when_range_already_committed() {
    // failure-mode-①: the sink delivered `[0, 100)` (Part a advanced the
    // authority to 100) but the terminal-commit ACK lagged the 10s wait →
    // committed >= end → SKIP. No duplicate.
    assert_eq!(
        watcher_terminal_resend_action(100, 0, 100),
        WatcherTerminalResendAction::SkipAlreadyCommitted,
        "committed == end must skip the re-send (no duplicate)"
    );
    assert_eq!(
        watcher_terminal_resend_action(150, 0, 100),
        WatcherTerminalResendAction::SkipAlreadyCommitted,
        "committed past end must skip the re-send (no duplicate)"
    );
}

#[test]
fn watcher_terminal_resend_partial_overlap_sends_full_not_suffix() {
    // codex BLOCKER 2: a partial overlap `start < committed < end` would in
    // principle allow a suffix-only re-send, but the watcher delivers RESPONSE
    // TEXT sliced by `response_sent_offset` (a render offset), NOT JSONL bytes
    // — so it cannot coherently map `[committed, end)`. The all-or-nothing sink
    // never actually produces this case (it advances to the FULL end on a
    // single confirmed post, or not at all). Decision: SendFull on committed<end
    // — no black-hole (missing content always re-delivered), no mis-offset send.
    assert_eq!(
        watcher_terminal_resend_action(60, 0, 100),
        WatcherTerminalResendAction::SendFull,
        "partial overlap must SendFull (no mis-offset suffix; no black-hole)"
    );
    // Boundary: committed just past start is still committed<end → SendFull.
    assert_eq!(
        watcher_terminal_resend_action(1, 0, 100),
        WatcherTerminalResendAction::SendFull,
        "committed just past start must SendFull (committed<end → re-send)"
    );
}

// #3041 P1-5 (§3.2 SAFETY INVARIANT): a cross-actor `Unknown` outcome (the
// ring recorded `Unknown` / the ACK timed out / target was missing / dropped /
// sink-errored) MUST route through committed-offset reconciliation, NOT a blind
// 10s re-send. So `Unknown` with `committed >= end` → SkipAlreadyCommitted (a
// foreign owner already committed the range; re-sending would duplicate), and
// `Unknown` with `committed < end` → SendFull (the range is uncovered; no
// black-hole). The decision is driven SOLELY by the committed offset — it
// consults the authority, never blind-sends on the Unknown signal alone.
#[test]
fn unknown_outcome_triggers_committed_offset_reconciliation_not_blind_resend() {
    use crate::services::cluster::stream_relay::DeliveryOutcome;
    // The fold: every failure/unconfirmed ACK arm collapses to `Unknown`.
    for ack in [
        SessionBoundRelayAckOutcome::RingUnknown,
        SessionBoundRelayAckOutcome::Dropped,
        SessionBoundRelayAckOutcome::SinkError,
        SessionBoundRelayAckOutcome::TimedOut,
        SessionBoundRelayAckOutcome::MissingTarget,
    ] {
        assert_eq!(
            session_bound_ack_delivery_outcome(ack),
            DeliveryOutcome::Unknown,
            "every failure/unconfirmed ACK arm folds to the cross-actor Unknown"
        );
    }

    // §3.2: an Unknown outcome reconciles against the committed offset. The
    // SAME `watcher_terminal_resend_action` gate that NotDelivered uses — no
    // separate blind-resend path exists for Unknown.
    let start = 100u64;
    let end = 356u64;
    // committed >= end: a foreign owner already committed the range → SKIP, NOT
    // a blind re-send (which would duplicate).
    assert_eq!(
        watcher_terminal_resend_action(end, start, end),
        WatcherTerminalResendAction::SkipAlreadyCommitted,
        "Unknown + committed>=end must consult the offset and SKIP (no blind 10s re-send / no duplicate)"
    );
    // committed < end: the range is genuinely uncovered → SendFull (no
    // black-hole). The decision came from the offset, not the Unknown signal.
    assert_eq!(
        watcher_terminal_resend_action(start, start, end),
        WatcherTerminalResendAction::SendFull,
        "Unknown + committed<end must SendFull via the offset authority (no black-hole)"
    );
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


//! #3479 Phase-1 rank-2: tests for the terminal-readiness predicates + the
//! pure buffer/message-id reconcilers. PURE MOVE from `tmux_watcher.rs`'s
//! `#[cfg(test)] mod tests` (zero logic change). Kept in a sibling `*_tests.rs`
//! so the production module stays within the
//! `src/services/discord/tmux_watcher/**` namespace LoC cap (test files are
//! excluded from the cap by the audit's `production_rust_files()` filter).

use super::*;

#[test]
fn terminal_relay_adopts_late_saved_inflight_message_ids() {
    let mut inflight = InflightTurnState::new(
        ProviderKind::Claude,
        123,
        Some("adk-cc".to_string()),
        42,
        1001,
        2002,
        "prompt".to_string(),
        Some("session".to_string()),
        Some("AgentDesk-claude-adk-cc".to_string()),
        Some("/tmp/out.jsonl".to_string()),
        None,
        0,
    );
    inflight.status_message_id = Some(3003);

    let mut placeholder_msg_id = None;
    let mut placeholder_from_restored_inflight = false;
    let mut status_panel_msg_id = None;

    adopt_watcher_terminal_message_ids_from_inflight(
        &mut placeholder_msg_id,
        &mut placeholder_from_restored_inflight,
        &mut status_panel_msg_id,
        &inflight,
        "AgentDesk-claude-adk-cc",
    );

    assert_eq!(placeholder_msg_id, Some(MessageId::new(2002)));
    assert!(placeholder_from_restored_inflight);
    assert_eq!(status_panel_msg_id, Some(MessageId::new(3003)));
}

#[test]
fn terminal_relay_does_not_adopt_inflight_for_other_tmux_session() {
    let mut inflight = InflightTurnState::new(
        ProviderKind::Claude,
        123,
        Some("adk-cc".to_string()),
        42,
        1001,
        2002,
        "prompt".to_string(),
        Some("session".to_string()),
        Some("AgentDesk-claude-other".to_string()),
        Some("/tmp/out.jsonl".to_string()),
        None,
        0,
    );
    inflight.status_message_id = Some(3003);

    let mut placeholder_msg_id = None;
    let mut placeholder_from_restored_inflight = false;
    let mut status_panel_msg_id = None;

    adopt_watcher_terminal_message_ids_from_inflight(
        &mut placeholder_msg_id,
        &mut placeholder_from_restored_inflight,
        &mut status_panel_msg_id,
        &inflight,
        "AgentDesk-claude-adk-cc",
    );

    assert_eq!(placeholder_msg_id, None);
    assert!(!placeholder_from_restored_inflight);
    assert_eq!(status_panel_msg_id, None);
}

// The transcript holds a fully written terminator envelope
// (`system/turn_duration`) and the watcher's `current_offset` lags the
// file size by one byte. Pre-fix the watcher would return Busy and the
// idle-queue drain would loop indefinitely (the production 9× recurrence
// observed on 2026-05-26: `hosted TUI structured turn state is busy`
// every 2s after #2789 froze the binding offset across quick-exit
// restarts). The strict-terminator override in `jsonl_ready_for_input`
// now classifies a fully-parsed terminator envelope as Ready regardless
// of the relay's last_offset; partial trailing fragments are still
// refused, so this is safe.
#[test]
fn claude_watcher_ready_treats_complete_terminator_envelope_as_ready() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        file.path(),
        r#"{"type":"system","subtype":"turn_duration","sessionId":"s"}"#,
    )
    .unwrap();
    let len = std::fs::metadata(file.path()).unwrap().len();

    assert_eq!(
        watcher_jsonl_turn_state_ready_for_input(
            &crate::services::provider::ProviderKind::Claude,
            Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui),
            file.path().to_str().unwrap(),
            len.saturating_sub(1),
        ),
        Some(true)
    );
}

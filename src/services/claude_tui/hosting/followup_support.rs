use std::sync::mpsc::Sender;

use crate::services::agent_protocol::StreamMessage;
use crate::services::claude::debug_log;

#[cfg(unix)]
const CLAUDE_TUI_BUSY_FOLLOWUP_NOTICE: &str = "⚠ Claude TUI가 아직 이전 터미널 턴을 처리 중이라 이 메시지를 주입하지 않았습니다. 현재 응답이 끝난 뒤 다시 보내 주세요.";
#[cfg(unix)]
pub(crate) fn emit_claude_tui_zero_harvest(
    kind: &str,
    report_channel_id: Option<u64>,
    tmux_session_name: &str,
    transcript_path: &str,
    start_offset: u64,
    transcript_len: u64,
) {
    tracing::warn!(
        tmux_session_name,
        transcript_path,
        start_offset,
        transcript_len,
        "claude_tui delivered turn harvested ZERO stream messages — the turn's response text never entered the bridge ({kind})"
    );
    crate::services::observability::emit_inflight_lifecycle_event(
        "claude",
        report_channel_id.unwrap_or(0),
        None,
        None,
        None,
        kind,
        serde_json::json!({
            "tmux_session_name": tmux_session_name,
            "transcript_path": transcript_path,
            "start_offset": start_offset,
            "transcript_len": transcript_len,
        }),
    );
}

#[cfg(unix)]
pub(super) fn emit_claude_tui_busy_followup_notice(
    sender: &Sender<StreamMessage>,
    tmux_session_name: &str,
    snapshot: &crate::services::claude_tui::input::PromptReadinessSnapshot,
    requeue_for_retry: bool,
) {
    tracing::warn!(
        tmux_session_name,
        prompt_marker_detected = snapshot.prompt_marker_detected,
        tmux_pane_alive = snapshot.tmux_pane_alive,
        capture_available = snapshot.capture_available,
        pane_tail = %snapshot.pane_tail,
        "claude_tui follow-up blocked before prompt submission because hosted TUI is busy"
    );
    debug_log(&format!(
        "Claude TUI follow-up blocked before prompt submission: session={} prompt_marker_detected={} tmux_pane_alive={} capture_available={} pane_tail:\n{}",
        tmux_session_name,
        snapshot.prompt_marker_detected,
        snapshot.tmux_pane_alive,
        snapshot.capture_available,
        snapshot.pane_tail
    ));
    if requeue_for_retry {
        return;
    }
    let _ = sender.send(StreamMessage::Text {
        content: CLAUDE_TUI_BUSY_FOLLOWUP_NOTICE.to_string(),
    });
    let _ = sender.send(StreamMessage::Done {
        result: String::new(),
        session_id: None,
    });
}

#[cfg(unix)]
pub(super) fn claude_tui_followup_busy_before_submit(
    tmux_session_name: &str,
    transcript_path: Option<&std::path::Path>,
) -> Option<crate::services::claude_tui::input::PromptReadinessSnapshot> {
    let snapshot = crate::services::claude_tui::input::prompt_readiness_snapshot(tmux_session_name);
    let transcript_turn_state = transcript_path.map(|transcript_path| {
        crate::services::claude_tui::transcript_tail::observe_transcript_turn_state(transcript_path)
    });
    claude_tui_followup_busy_before_submit_from_snapshot(snapshot, transcript_turn_state)
}

#[cfg(unix)]
pub(crate) fn claude_tui_followup_busy_before_submit_from_snapshot(
    snapshot: crate::services::claude_tui::input::PromptReadinessSnapshot,
    transcript_turn_state: Option<crate::services::tui_turn_state::TuiTurnState>,
) -> Option<crate::services::claude_tui::input::PromptReadinessSnapshot> {
    (snapshot.tmux_pane_alive && transcript_turn_state.is_some_and(|s| s.is_busy()))
        .then_some(snapshot)
}

#[cfg(unix)]
pub(super) fn claude_tui_prompt_remained_in_input_buffer(
    snapshot: &crate::services::claude_tui::input::PromptReadinessSnapshot,
    prompt: &str,
) -> bool {
    if !snapshot.tmux_pane_alive || !snapshot.capture_available {
        return false;
    }
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return false;
    }
    snapshot.pane_tail.lines().rev().take(12).any(|line| {
        let trimmed = line.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{00a0}');
        let Some(rest) = trimmed.strip_prefix('\u{276f}') else {
            return false;
        };
        let rest = rest.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{00a0}');
        !crate::services::tui_input::human_frame::opens_discord_prompt(rest)
            && rest.contains(prompt)
    })
}

#[cfg(unix)]
pub(super) fn claude_tui_zero_advance_input_buffer_error(
    tmux_session_name: &str,
    transcript_path: &str,
    start_offset: u64,
    snapshot: &crate::services::claude_tui::input::PromptReadinessSnapshot,
) -> String {
    format!(
        "claude tui follow-up produced no new transcript bytes and prompt remained in TUI input buffer; tmux_session={}; transcript_path={}; start_offset={}; capture_available={}; prompt_marker_detected={}; pane_tail={}",
        tmux_session_name,
        transcript_path,
        start_offset,
        snapshot.capture_available,
        snapshot.prompt_marker_detected,
        snapshot.pane_tail
    )
}

#[cfg(all(test, unix))]
mod claude_tui_prompt_buffer_tests {
    use super::*;

    #[test]
    fn detects_stuck_followup_prompt_even_when_generic_draft_heuristic_ignores_footer() {
        let snapshot = crate::services::claude_tui::input::PromptReadinessSnapshot {
            prompt_marker_detected: true,
            tmux_pane_alive: true,
            capture_available: true,
            pane_tail: "\
✻ Baked for 10m 9s
────────────────────────────────────────────────────────────────────────────
❯\u{00a0}응답에 정확히 한 줄로 [E2E:E6:AFTER] 만 출력해줘.
────────────────────────────────────────────────────────────────────────────
  CLAUDE.md: 1, MCP: 2 │ Tools: 5 done
  ⏵⏵ bypass permissions on"
                .to_string(),
        };

        assert!(claude_tui_prompt_remained_in_input_buffer(
            &snapshot,
            "응답에 정확히 한 줄로 [E2E:E6:AFTER] 만 출력해줘."
        ));
    }
}

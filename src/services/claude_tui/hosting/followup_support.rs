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

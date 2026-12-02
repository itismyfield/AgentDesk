use super::{
    build_placeholder_status_block, format_for_discord, format_for_discord_with_provider,
    format_for_discord_with_status_panel,
};
use crate::services::provider::ProviderKind;

#[test]
fn format_for_discord_does_not_insert_blank_line_before_header() {
    let input = "previous line\n## Heading\nfollowing line";
    let output = format_for_discord(input);
    assert_eq!(output, "previous line\n**Heading**\nfollowing line");
}

#[test]
fn format_for_discord_sanitizes_provider_reuse_chrome_then_user_subagent_3818() {
    let input = "[Provider Session Reuse]\n\
The prior authoritative Discord, role, and tool instructions already present in this \
Codex thread still apply. Treat only this turn's user request, reply context, uploaded \
files, and memory recall below as new actionable input.\n\n\
No response requested.\n\
[User: 0hbujang (ID: 343742347365974026)] \
<subagent_notification>{\"agent_path\":\"/tmp/private-agent\",\"status\":{\"completed\":\"Review complete.\"}}</subagent_notification>";

    let output = format_for_discord_with_provider(input, &ProviderKind::Codex);
    assert!(output.contains("Subagent completed"));
    assert!(output.contains("Review complete."));
    assert!(!output.contains("[Provider Session Reuse]"));
    assert!(!output.contains("No response requested."));
    assert!(!output.contains("[User:"));
    assert!(!output.contains("<subagent_notification>"));
    assert!(!output.contains("agent_path"));
    assert!(!output.contains("/tmp/private-agent"));

    let status_panel_output = format_for_discord_with_status_panel(input, &ProviderKind::Codex);
    assert!(status_panel_output.contains("Subagent completed"));
    assert!(!status_panel_output.contains("<subagent_notification>"));
    assert!(!status_panel_output.contains("[User:"));
}

#[test]
fn placeholder_status_block_summarizes_subagent_notification_3818() {
    let input = r#"<subagent_notification>
{"agent_path":"/tmp/private-agent","status":{"completed":"Review complete.\n\nVERDICT: CLEAN"}}
</subagent_notification>"#;

    let from_full_response = build_placeholder_status_block("⠙", None, None, input);
    assert!(from_full_response.contains("Subagent completed"));
    assert!(!from_full_response.contains("<subagent_notification>"));
    assert!(!from_full_response.contains("agent_path"));
    assert!(!from_full_response.contains("/tmp/private-agent"));

    let from_current_tool = build_placeholder_status_block("⠙", None, Some(input), "");
    assert!(from_current_tool.contains("Subagent completed"));
    assert!(!from_current_tool.contains("<subagent_notification>"));
    assert!(!from_current_tool.contains("agent_path"));
    assert!(!from_current_tool.contains("/tmp/private-agent"));
}

#[test]
fn format_for_discord_preserves_blank_lines_inside_code_block_3475() {
    // #3475 acceptance: the blank-line collapse must NOT touch code block
    // contents, so relayed code/tool output keeps its intentional spacing.
    let input = "before\n```text\nline1\n\n\n\nline2\n```\nafter";
    let output = format_for_discord(input);
    assert_eq!(output, input);
    // Prose around the fence still collapses normally.
    let mixed = "p1\n\n\n\n```\ncode\n\n\n\nmore\n```\n\n\n\np2";
    let mixed_out = format_for_discord(mixed);
    assert_eq!(mixed_out, "p1\n\n```\ncode\n\n\n\nmore\n```\n\np2");
}

#[test]
fn finalize_stale_streaming_footer_strips_completed_body() {
    // #3104: a turn that streamed then returned idle leaves the last edit
    // text ending in `⠏ 계속 처리 중`; finalize must strip it.
    let last_edit = "E2E answer\n- did the work\n\n⠏ 계속 처리 중";
    let finalized = super::finalize_stale_streaming_footer(last_edit, &ProviderKind::Claude);
    assert_eq!(finalized.as_deref(), Some("E2E answer\n- did the work"));
}

#[test]
fn format_for_discord_removes_leading_tui_no_response_chrome() {
    let input = "No response requested.\n\nFinal answer";
    let output = format_for_discord_with_provider(input, &ProviderKind::Claude);
    assert_eq!(output, "Final answer");
}

#[test]
fn format_for_discord_preserves_legitimate_no_response_sentence() {
    let input = "No response requested. But here is the explanation.";
    let output = format_for_discord_with_provider(input, &ProviderKind::Claude);
    assert_eq!(output, input);
}

#[test]
fn format_for_discord_removes_stacked_streaming_status_footers() {
    let input = "Final answer\n\n⠋ Processing...\n⠙ Working...";
    let output = format_for_discord_with_provider(input, &ProviderKind::Claude);
    assert_eq!(output, "Final answer");
}

#[test]
fn format_for_discord_keeps_trailing_ascii_table_row() {
    let input = "Final answer\n| Processing fee | 3% |";
    let output = format_for_discord_with_provider(input, &ProviderKind::Claude);
    assert_eq!(output, input);
}

mod a0_characterization_tests {
    use super::super::{DISCORD_MSG_LIMIT, char_count, long_message_reply_builders, split_message};

    #[test]
    fn a0_split_message_keeps_700_korean_chars_as_one_chunk_issue_4214() {
        let body = "가".repeat(700);
        assert!(
            body.len() > DISCORD_MSG_LIMIT,
            "UTF-8 byte length reproduces the old premature split condition"
        );
        assert_eq!(char_count(&body), 700);

        let chunks = split_message(&body);
        assert_eq!(chunks.len(), 1, "700 Korean chars fit one Discord message");
        assert_eq!(chunks[0], body);

        let replies = long_message_reply_builders(&body);
        assert_eq!(
            replies.len(),
            1,
            "reply builders must not enter the delayed multi-chunk path"
        );
        assert_eq!(
            serde_json::to_value(
                replies[0]
                    .1
                    .clone()
                    .to_slash_initial_response(Default::default())
            )
            .unwrap()["content"]
                .as_str(),
            Some(body.as_str()),
            "single reply preserves the original Korean body"
        );
    }

    #[test]
    fn a0_split_message_leading_newline_does_not_emit_an_empty_chunk() {
        // Issue #1043 guard.
        let body = format!("\n{}", "a".repeat(2200));
        let chunks = split_message(&body);
        assert!(
            chunks.iter().all(|c| !c.is_empty()),
            "no empty chunk may be emitted (#1043)"
        );
        assert!(chunks.len() >= 2, "the long body still splits");
    }

}

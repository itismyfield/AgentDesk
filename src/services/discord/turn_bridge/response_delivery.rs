//! Response-delivery helpers for the turn bridge.

use super::*;

const PROMPT_TOO_LONG_DETAIL_MARKER: &str = "__prompt too long__";

pub(in crate::services::discord) fn stream_body_ownership_peek(
    channel_id: ChannelId,
    inflight: &InflightTurnState,
    can_deliver_directly: bool,
) -> Result<bool, crate::services::tui_o::cutover::IdentityError> {
    terminal_controller_cutover::bridge_o_body_peek_decision(
        channel_id,
        inflight,
        can_deliver_directly,
    )
}

pub(super) fn prompt_too_long_guidance(detail: &str) -> String {
    crate::services::discord::formatting::owner_error_response(
        "현재 대화가 provider의 컨텍스트 한도를 넘었어요.\n`/compact`로 대화를 압축하거나 요청을 짧게 줄여 다시 보내 주세요.",
        &format!("{PROMPT_TOO_LONG_DETAIL_MARKER}\n{}", detail.trim()),
    )
}

pub(super) fn prompt_too_long_detail_from_guidance(guidance: &str) -> Option<&str> {
    let (_, folded_detail) = guidance.split_once(PROMPT_TOO_LONG_DETAIL_MARKER)?;
    folded_detail
        .strip_prefix('\n')
        .unwrap_or(folded_detail)
        .strip_suffix("\n```||")
}

pub(super) fn response_portion_after_offset(
    full_response: &str,
    response_sent_offset: usize,
) -> &str {
    full_response.get(response_sent_offset..).unwrap_or("")
}

pub(super) fn terminal_delivery_response_after_offset(
    full_response: &str,
    response_sent_offset: usize,
    empty_response_notice: Option<&str>,
) -> String {
    let raw_response =
        response_portion_after_offset(full_response, response_sent_offset).to_string();
    let stripped_response =
        super::super::response_sanitizer::strip_leading_tui_response_chrome(&raw_response);
    if !raw_response.trim().is_empty() && stripped_response.trim().is_empty() {
        return String::new();
    }
    let mut delivery_response = stripped_response;
    if delivery_response.trim().is_empty()
        && let Some(notice) = empty_response_notice
    {
        delivery_response = notice.to_string();
    }
    delivery_response
}

/// Whether a terminal delivery sends no assistant answer (nothing, or only a notice), normalized
/// as delivery does. Such a delivery only reads body ownership; one sending an answer claims it.
pub(super) fn no_answer(full_response: &str, response_sent_offset: usize, delivery: &str) -> bool {
    delivery.trim().is_empty()
        || terminal_delivery_response_after_offset(full_response, response_sent_offset, None)
            .trim()
            .is_empty()
}

fn is_agy(provider: &ProviderKind) -> bool {
    matches!(provider, ProviderKind::Antigravity)
}

/// agy's Done joins the same Text deltas the bridge composed; composition only adds or trims `\n`,
/// so the prefix check skips newlines and nothing else.
fn starts_with_posted(done: &str, posted: &str) -> bool {
    let mut done = done.chars().filter(|c| *c != '\n');
    posted
        .chars()
        .filter(|c| *c != '\n')
        .all(|c| done.next() == Some(c))
}

/// agy posts rollover parts as final text; Done keeps them only when its body starts with them.
pub(super) fn rollover_parts_stay_posted(
    provider: &ProviderKind,
    posted: Option<&str>,
    done_result: &str,
) -> bool {
    is_agy(provider) && posted.is_some_and(|posted| starts_with_posted(done_result, posted))
}

/// An agy Done that does not start with its already posted parts replaces the whole answer.
pub(super) fn done_replaces_posted_parts(
    provider: &ProviderKind,
    posted: Option<&str>,
    response_sent_offset: usize,
    done_result: &str,
) -> bool {
    is_agy(provider)
        && response_sent_offset > 0
        && !done_result.trim().is_empty()
        && !rollover_parts_stay_posted(provider, posted, done_result)
}

pub(super) fn done_result_requires_full_terminal_replay(
    full_response: &str,
    result: &str,
    response_sent_offset: usize,
    streamed_assistant_text_this_turn: bool,
) -> bool {
    response_sent_offset > 0
        && streamed_assistant_text_this_turn
        && super::super::formatting::needs_multiple_messages(result)
        && !result.trim().is_empty()
        && full_response.trim() == result.trim()
}

#[cfg(test)]
mod tests {
    use super::{
        done_result_requires_full_terminal_replay, prompt_too_long_detail_from_guidance,
        prompt_too_long_guidance, terminal_delivery_response_after_offset,
    };
    use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};
    use crate::domain::message_split::DISCORD_MSG_LIMIT;

    #[test]
    fn transcript_event_append_preserves_payload_and_kind() {
        use SessionTranscriptEventKind::{
            Assistant, Error, Result, System, Task, Thinking, ToolUse,
        };

        let cases = [
            (Assistant, "  reply\n", None, None, None, true),
            (Assistant, " \t\n", None, None, Some("info"), false),
            (Assistant, "", Some(" summary "), None, None, true),
            (ToolUse, "", Some(" \n"), Some(" tool "), None, true),
            (ToolUse, "", Some(" \n"), Some("\t "), None, false),
            (Thinking, "", None, None, Some("info"), true),
            (Result, "", None, None, None, true),
            (Error, "", None, None, None, true),
            (Task, "", None, None, Some("running"), true),
            (System, "", None, None, None, true),
        ];
        let mut events = Vec::new();
        let mut expected = Vec::new();
        for (kind, content, summary, tool_name, status, keep) in cases {
            let event = SessionTranscriptEvent {
                content: content.to_owned(),
                summary: summary.map(str::to_owned),
                tool_name: tool_name.map(str::to_owned),
                status: status.map(str::to_owned),
                ..SessionTranscriptEvent::new(kind)
            };
            if keep {
                expected.push(event.clone());
            }
            SessionTranscriptEvent::append(&mut events, event);
        }
        assert_eq!(events, expected);
    }

    #[test]
    fn terminal_delivery_after_rollover_includes_authoritative_tail() {
        let frozen_prefix = "probe 품질 검토 결과, 현재 관측된 ";
        let terminal_body = format!("{frozen_prefix}기준으로는 실패입니다");

        let delivered_tail =
            terminal_delivery_response_after_offset(&terminal_body, frozen_prefix.len(), None);

        assert_eq!(delivered_tail, "기준으로는 실패입니다");
    }

    #[test]
    fn terminal_error_after_rollover_delivers_error_text_not_recovery_notice() {
        let error = "Error: transport failed".to_string();
        let mut response_sent_offset = 900usize;
        let mut state = crate::services::discord::InflightTurnState::new(
            crate::services::provider::ProviderKind::Claude,
            1,
            Some("adk-cc".to_string()),
            42,
            5001,
            5002,
            "prompt".to_string(),
            Some("session".to_string()),
            Some("AgentDesk-claude-adk-cc-1".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            None,
            10,
        );

        super::super::retry_state::sync_terminal_error_delivery_state(
            &error,
            &mut response_sent_offset,
            &mut state,
        );
        let delivered = terminal_delivery_response_after_offset(&error, response_sent_offset, None);

        assert_eq!(response_sent_offset, 0);
        assert_eq!(delivered, error);
        assert!(!delivered.contains("세션 복구 중"));
    }

    #[test]
    fn prompt_too_long_guidance_round_trips_folded_provider_detail() {
        let detail = "Error: request failed\nstderr: context_length_exceeded: private detail";
        let guidance = prompt_too_long_guidance(detail);

        assert_eq!(
            prompt_too_long_detail_from_guidance(&guidance),
            Some(detail)
        );
        assert!(guidance.contains("`/compact`"));
        assert!(guidance.contains("요청을 짧게"));
    }

    #[test]
    fn long_authoritative_done_after_rollover_replays_full_body() {
        // The fixture is Korean, so it must clear the limit in CHARACTERS, not
        // only in UTF-8 bytes: the old `repeat(220)` body was 2891 bytes but
        // only 1991 characters — it fit one Discord message and passed this
        // test purely on the byte comparison the predicate no longer makes.
        let frozen_prefix = "probe 품질 ".repeat(240);
        let terminal_tail = "기준으로는 실패입니다";
        let terminal_body = format!("{frozen_prefix}{terminal_tail}");
        assert!(terminal_body.len() > DISCORD_MSG_LIMIT);
        assert!(terminal_body.chars().count() > DISCORD_MSG_LIMIT);

        assert!(done_result_requires_full_terminal_replay(
            &terminal_body,
            &terminal_body,
            frozen_prefix.len(),
            true,
        ));
    }

    /// A Korean answer is ~3 UTF-8 bytes per character, so the old
    /// `result.len() > DISCORD_MSG_LIMIT` byte check declared a comfortably
    /// single-message body "long" at ~667 characters and reset the delivery
    /// offset to replay the whole answer down the terminal-chunk path. (It did
    /// not split the body: `split_message` already counts characters and
    /// returns one chunk here.) The gate must count characters, like
    /// `split_message` does.
    #[test]
    fn korean_answer_under_the_character_limit_stays_one_message() {
        let body = "한".repeat(900);
        assert!(
            body.len() > DISCORD_MSG_LIMIT,
            "2700 bytes, over the byte limit"
        );
        assert!(!done_result_requires_full_terminal_replay(
            &body, &body, 900, true
        ));

        let overflowing = "한".repeat(2100);
        assert!(done_result_requires_full_terminal_replay(
            &overflowing,
            &overflowing,
            900,
            true,
        ));
    }
}
#[cfg(test)]
mod streaming_edit_text_tests {
    use super::*;

    #[test]
    fn empty_response_notice_is_delivery_only_not_history_payload() {
        let full_response = String::new();
        let rendered =
            terminal_delivery_response_after_offset(&full_response, 0, Some("(No response)"));

        assert_eq!(rendered, "(No response)");
        assert!(full_response.is_empty());
    }
}

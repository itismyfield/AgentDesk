/// Recognize provider-generated error-only transcript envelopes that can be
/// emitted without a typed terminal error event.
///
/// Keep this intentionally narrow: ordinary assistant prose such as
/// `Error summary: ...` is still a deliverable response.
const UNKNOWN_PROVIDER_ERROR_PREFIXES: &[&str] = &[
    "error: unknown codex error",
    "error: unknown claude error",
    "error: unknown antigravity error",
];

pub(crate) fn is_strong_provider_error_transcript(message: &str) -> bool {
    let trimmed = message.trim();
    let lower = trimmed.to_ascii_lowercase();
    is_single_api_error_envelope(trimmed, &lower)
        || is_unwrapped_api_error_line(trimmed, &lower)
        || matches_error_prefix(|prefix| has_explicit_suffix_boundary(&lower, prefix))
        || is_provider_error_presentation(&lower)
        || is_explicit_provider_error_line(&lower)
}

fn matches_error_prefix(mut predicate: impl FnMut(&str) -> bool) -> bool {
    UNKNOWN_PROVIDER_ERROR_PREFIXES
        .iter()
        .copied()
        .any(&mut predicate)
        || crate::domain::provider::retired_provider_ids()
            .iter()
            .any(|provider| predicate(&format!("error: unknown {provider} error")))
}

fn is_single_api_error_envelope(trimmed: &str, lower: &str) -> bool {
    let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    else {
        return false;
    };
    lower.starts_with("[api error:")
        && !inner
            .chars()
            .any(|character| matches!(character, '[' | ']' | '\n' | '\r'))
        && !inner.trim().is_empty()
}

fn is_unwrapped_api_error_line(trimmed: &str, lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("api error:") else {
        return false;
    };
    !trimmed.contains(['\n', '\r'])
        && rest.trim()
            == "server is temporarily limiting requests (not your usage limit) · the usage limit has been reached"
}

fn has_explicit_suffix_boundary(message: &str, prefix: &str) -> bool {
    let Some(suffix) = message.strip_prefix(prefix) else {
        return false;
    };
    if suffix.is_empty() {
        return true;
    }
    let suffix = suffix.trim_start_matches(|character| matches!(character, ' ' | '\t'));
    matches!(
        suffix.chars().next(),
        Some(':' | '\n' | '\r' | '(' | '[' | '{' | ';')
    )
}

/// Discord delivery wraps typed provider failures in a user-facing error
/// block. The wrapper is still an error-only response, not useful routine
/// work, so recognize it without matching ordinary prose that merely mentions
/// an error or a rate limit.
fn is_provider_error_presentation(lower: &str) -> bool {
    let framed = lower.contains("||")
        && lower.contains("```")
        && lower.contains("provider")
        && lower.ends_with("```||");
    if !framed {
        return false;
    }

    matches_error_prefix(|prefix| lower.contains(prefix))
        || has_rate_limit_marker(lower)
        || (lower.starts_with("⚠️ provider가 응답을 완료하지 못했어요.")
            && (lower.contains("||**상세**")
                || lower
                    .lines()
                    .any(|line| is_explicit_provider_error_line(line.trim()))))
}

/// A provider CLI may surface a failure directly as an `Error: ...`
/// transcript. Require a known transport/provider marker so a legitimate
/// report beginning with `Error:` remains deliverable.
fn is_explicit_provider_error_line(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("error:") else {
        return false;
    };
    let rest = rest.trim_start();
    rest.chars().count() <= 2_000 && has_provider_error_marker_at_start(rest)
}

fn has_rate_limit_marker(lower: &str) -> bool {
    [
        "apierror",
        "ai_apicallerror",
        "too many requests",
        "rate limit",
        "rate-limit",
        "status code (429)",
        "status code: 429",
        "http 429",
        "statuscode: 429",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn has_provider_error_marker_at_start(lower: &str) -> bool {
    [
        "agy returned an empty response",
        "apierror",
        "ai_apicallerror",
        "too many requests",
        "rate limit",
        "rate-limit",
        "status code (429)",
        "status code: 429",
        "http 429",
        "statuscode: 429",
    ]
    .iter()
    .any(|marker| {
        let Some(suffix) = lower.strip_prefix(marker) else {
            return false;
        };
        suffix.is_empty()
            || matches!(
                suffix.chars().next(),
                Some(':' | '(' | '[' | '{' | ';' | ' ')
            )
    })
}

#[cfg(test)]
mod tests {
    use super::{RATE_LIMIT_MARKERS, is_strong_provider_error_transcript};

    #[test]
    fn shared_rate_limit_marker_contract() {
        assert_eq!(
            RATE_LIMIT_MARKERS,
            &[
                "apierror",
                "ai_apicallerror",
                "too many requests",
                "rate limit",
                "rate-limit",
                "status code (429)",
                "status code: 429",
                "http 429",
                "statuscode: 429",
            ]
        );

        let discord_block =
            |marker: &str| format!("Provider error\n||```text\nDetails: {marker}\n```||");
        for marker in RATE_LIMIT_MARKERS {
            let block = discord_block(marker);
            let line = format!("Error: {marker}: failed");
            let joined = format!("Error: {marker}x");
            assert!(is_strong_provider_error_transcript(&block), "{block}");
            assert!(is_strong_provider_error_transcript(&line), "{line}");
            assert!(!is_strong_provider_error_transcript(&joined), "{joined}");
        }

        let agy = "AGY returned an empty response";
        assert!(is_strong_provider_error_transcript(&format!("Error: {agy}")));
        assert!(!is_strong_provider_error_transcript(&discord_block(agy)));
    }

    #[test]
    fn recognizes_narrow_provider_error_envelopes() {
        for message in [
            "[API Error: 400 status code (no body)]",
            "API Error: Server is temporarily limiting requests (not your usage limit) · The usage limit has been reached",
            "Error: Unknown OpenCode error",
            "Error: Unknown Codex error: provider exited",
            "Error: Unknown Codex error (exit code 1)",
            "Error: Unknown Codex error\nstderr: provider exited",
            "Error: Unknown Qwen error",
            "Error: Unknown Gemini error",
            "Error: Unknown Claude error",
            "Error: AI_APICallError: Too Many Requests (429)",
            "Error: APIError",
            "Error: APIError: upstream request failed",
            "Error: AGY returned an empty response because a tool permission was denied in headless mode.",
            "⚠️ provider가 응답을 완료하지 못했어요.\n||**상세**\n```text\nError: AGY returned an empty response because a tool permission was denied in headless mode.\n```||",
            "⚠️ provider가 응답을 완료하지 못했어요.\n||**상세**\n```text\nError: Unknown OpenCode error\n```||",
            "⚠️ provider가 응답을 완료하지 못했어요.\n같은 요청을 다시 시도해 주세요. 문제가 반복되면 `!clear`로 세션을 초기화한 뒤 다시 보내 주세요.\n||**상세**\n```text\nError: Timeout waiting for Codex rollout transcript\n```||",
            "⚠️ provider가 응답을 완료하지 못했어요.\n||**상세**\n```text\nError: APIError\n```||",
            "⚠️ provider가 응답을 완료하지 못했어요.\n||**상세**\n```text\nAI_APICallError: statusCode: 429\n```||",
        ] {
            assert!(
                is_strong_provider_error_transcript(message),
                "expected provider error envelope: {message}"
            );
        }
    }

    #[test]
    fn ignores_normal_error_discussion() {
        for message in [
            "Error summary: CI failed in lint; the fix is ready.",
            "Error: Unknown Codex error handling is documented here.",
            "Error: a report about an APIError is ready.",
            "API Error: a report about error handling is ready.",
            "API Error: The rate limit incident was resolved; today's briefing was delivered.",
            "API Error: An APIError explanation is ready for the report.",
            "Provider documentation updated.\n||```text\nWhen \"The usage limit has been reached\" appears, check the account quota.\n```||",
            "[API Error: 400 status code (no body)] follow-up explanation",
            "[API Error: 400 status code (no body)]\nretry succeeded",
            "[API Error: 400 status code (no body)",
            "Error: a report about an AI_APICallError is ready.",
            "The provider returned Too Many Requests; the retry succeeded.",
            "Provider error example: ||```text\nError: AGY returned an empty response\n```||\nThe retry succeeded.",
            "⚠️ provider가 응답을 완료하지 못했어요.\n같은 요청을 다시 시도해 주세요. 문제가 반복되면 `!clear`로 세션을 초기화한 뒤 다시 보내 주세요.\n||**상세**\n```text\nError: Timeout waiting for Codex rollout transcript\n```|| 복구 후 정상 응답했습니다.",
        ] {
            assert!(
                !is_strong_provider_error_transcript(message),
                "unexpected provider error envelope: {message}"
            );
        }
    }
}

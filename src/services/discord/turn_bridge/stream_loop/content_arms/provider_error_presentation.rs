use crate::services::discord::formatting::{owner_error_response, provider_error_detail};
use crate::services::turn_summary_line::{
    PROVIDER_FAILURE_SUMMARY, explicit_account_limit, quota_summary,
};
use chrono::{DateTime, Utc};

pub(super) enum ProviderErrorPresentation {
    PromptTooLong(String),
    Failure(String),
}

pub(super) fn provider_error_presentation(
    provider_name: &str,
    message: &str,
    stderr: &str,
    now: DateTime<Utc>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> ProviderErrorPresentation {
    let combined = format!("{message} {stderr}").to_lowercase();
    let prompt_too_long = combined.contains("prompt is too long")
        || combined.contains("prompt too long")
        || combined.contains("context_length_exceeded")
        || combined.contains("max_tokens")
        || combined.contains("context window")
        || combined.contains("token limit");
    let detail = provider_error_detail(message, stderr);
    if prompt_too_long && !explicit_account_limit(provider_name, &combined) {
        return ProviderErrorPresentation::PromptTooLong(
            super::super::super::response_delivery::prompt_too_long_guidance(&detail),
        );
    }

    let summary = quota_summary(provider_name, message, stderr, Some(now), fallback)
        .unwrap_or_else(|| format!(
            "{PROVIDER_FAILURE_SUMMARY}\n같은 요청을 다시 시도해 주세요. 문제가 반복되면 `!clear`로 세션을 초기화한 뒤 다시 보내 주세요."
        ));
    ProviderErrorPresentation::Failure(owner_error_response(&summary, &detail))
}

#[cfg(test)]
mod tests {
    use super::{ProviderErrorPresentation, Utc};
    fn provider_error_presentation(
        provider: &str,
        message: &str,
        code: &str,
        now: chrono::DateTime<Utc>,
    ) -> ProviderErrorPresentation {
        super::provider_error_presentation(provider, message, code, now, || None)
    }
    use crate::services::provider::ProviderKind;
    use chrono::TimeZone;

    #[test]
    fn account_quota_guidance_uses_kst_reset() {
        let now = Utc.with_ymd_and_hms(2026, 12, 4, 0, 0, 0).unwrap();
        for (provider, message, stderr, quota) in [
            (
                ProviderKind::Antigravity,
                "RESOURCE_EXHAUSTED (code 429): Individual quota reached for this model. Resets in 145h16m40s.",
                "",
                Some(("Antigravity", Some("2026-12-10 10:16:40 KST"))),
            ),
            (
                ProviderKind::Antigravity,
                r#"RESOURCE_EXHAUSTED: {"message":"Individual quota reached","metadata":{"quotaResetTime":"2026-12-04T03:15:00-05:00"}}"#,
                "",
                Some(("Antigravity", Some("2026-12-04 17:15:00 KST"))),
            ),
            (
                ProviderKind::Claude,
                "request failed",
                "You've hit your usage limit · resets 7pm (America/Los_Angeles)",
                Some(("Claude", Some("2026-12-04 12:00:00 KST"))),
            ),
            (
                ProviderKind::Codex,
                r#"{"error":{"type":"usage_limit_reached","message":"You've hit your limit.","resets_at":1796372100}}"#,
                "",
                Some(("Codex", Some("2026-12-04 17:15:00 KST"))),
            ),
            (
                ProviderKind::Codex,
                "You’ve hit your usage limit … try again at Dec 13th, 2026 10:29 AM",
                "",
                Some(("Codex", Some("2026-12-13 10:29:00 KST"))),
            ),
            (
                ProviderKind::Codex,
                "request failed",
                "Usage limit reached. TRY AGAIN AT jAn 1ST, 2027 12:05 am.",
                Some(("Codex", Some("2027-01-01 00:05:00 KST"))),
            ),
            (
                ProviderKind::Codex,
                "Usage limit reached. Try again at February 22nd, 2027 12:00 PM.",
                "",
                Some(("Codex", Some("2027-02-22 12:00:00 KST"))),
            ),
            (
                ProviderKind::Codex,
                "Usage limit reached. Try again at Mar 3rd, 2027 7:58 pm.",
                "",
                Some(("Codex", Some("2027-03-03 19:58:00 KST"))),
            ),
            (
                ProviderKind::Codex,
                "Usage limit reached. Try again at Feb 29th, 2026 10:29 AM.",
                "",
                Some(("Codex", None)),
            ),
            (
                ProviderKind::Codex,
                "Usage limit reached. Try again at Dec 13th, 2026 13:29 PM.",
                "",
                Some(("Codex", None)),
            ),
            (
                ProviderKind::Codex,
                "Usage limit reached. Try again at Dec 13rd, 2026 10:29 AM.",
                "",
                Some(("Codex", None)),
            ),
            (
                ProviderKind::Claude,
                "Usage limit reached. Try again at Dec 13th, 2026 10:29 AM.",
                "",
                Some(("Claude", None)),
            ),
            (
                ProviderKind::Codex,
                "You've hit your limit. Try again at 7:58 PM.",
                "",
                Some(("Codex", None)),
            ),
            (
                ProviderKind::Claude,
                "You've hit your 5-hour usage limit · resets 7pm (Asia/Seoul)",
                "",
                Some(("Claude", Some("2026-12-04 19:00:00 KST"))),
            ),
            (ProviderKind::Claude, "request failed", "", None),
            (
                ProviderKind::Claude,
                "API Error: Server is temporarily limiting requests (not your usage limit) · The usage limit has been reached",
                "",
                Some(("Claude", None)),
            ),
            (
                ProviderKind::Claude,
                "HTTP 429: Server is temporarily limiting requests (not your usage limit)",
                "rate_limit_error",
                None,
            ),
            (ProviderKind::Antigravity, "HTTP 429", "", None),
            (ProviderKind::Codex, "rate limit exceeded", "", None),
        ] {
            let ProviderErrorPresentation::Failure(response) =
                provider_error_presentation(provider.display_name(), message, stderr, now)
            else {
                panic!("expected provider failure for {message}");
            };
            let (summary, detail) = response.split_once("||**상세**\n```text\n").unwrap();
            assert!(summary.starts_with("⚠️ provider가 응답을 완료하지 못했어요.\n"));
            assert!(detail.starts_with(&format!("Error: {message}")));
            assert!(detail.contains(stderr));
            assert!(detail.ends_with("```||"));
            if let Some((name, reset)) = quota {
                assert!(
                    summary.contains(&format!("{name} 계정 사용량 한도")),
                    "{response}"
                );
                if let Some(reset) = reset {
                    assert!(summary.contains("재설정 시각"), "{response}");
                    assert!(summary.contains(reset), "{response}");
                } else {
                    assert!(!summary.contains("재설정 시각"), "{response}");
                    assert!(!summary.contains("KST"), "{response}");
                }
                assert_eq!(
                    summary.contains("다시 시도"),
                    name == "Claude",
                    "{response}"
                );
                assert_eq!(
                    summary.contains("계정으로 전환"),
                    name == "Claude",
                    "{response}"
                );
                assert!(!summary.contains("!clear"), "{response}");
            } else {
                assert_eq!(
                    summary.lines().nth(1),
                    Some(
                        "같은 요청을 다시 시도해 주세요. 문제가 반복되면 `!clear`로 세션을 초기화한 뒤 다시 보내 주세요."
                    ),
                    "{response}"
                );
            }
        }
    }

    #[test]
    fn claude_failed_result_distinguishes_account_limits_from_transport_failures() {
        use crate::services::agent_protocol::StreamMessage;
        use crate::services::session_backend::{StreamLineState, parse_stream_message_with_state};

        for (raw, limited) in [
            (
                "API Error: 429 rate_limit_error: your organization's rate limit was exceeded",
                true,
            ),
            (
                "API Error: quota_exceeded: account token limit reached",
                true,
            ),
            ("quota_exceeded", true),
            ("API Error: weekly limit reached", true),
            (
                "You have reached your specified API usage limits. You will regain access on 2026-12-31 at 00:00 UTC.",
                true,
            ),
            ("You've hit your Opus usage limit", true),
            ("RESOURCE_EXHAUSTED", true),
            ("The proxy exceeded the rate limit", false),
            (
                "Usage limit lookup timed out: retry deadline exceeded",
                false,
            ),
            (
                "You haven't reached your usage limit; the server is busy",
                false,
            ),
            ("Could not fetch usage limits: service unavailable", false),
            ("HTTP 429 Too Many Requests", false),
            ("API connection timed out", false),
        ] {
            let row = serde_json::json!({"type":"result","is_error":true,"errors":[],"result":raw});
            let Some(StreamMessage::Error {
                message, stderr, ..
            }) = parse_stream_message_with_state(&row, &StreamLineState::new())
            else {
                panic!("expected error")
            };
            if limited {
                assert!(
                    super::super::super::provider_recovery::profile_retry_eligible(
                        1, false, "", &message, &stderr
                    ),
                    "{raw}"
                );
                assert!(super::explicit_account_limit("Claude", raw), "{raw}");
            }
            let ProviderErrorPresentation::Failure(notice) =
                provider_error_presentation("Claude", &message, &stderr, Utc::now())
            else {
                panic!("expected notice")
            };
            let (summary, detail) = notice.split_once("||**상세**").unwrap();
            assert_eq!(
                summary.contains("Claude 계정 사용량 한도"),
                limited,
                "{raw}"
            );
            assert_eq!(summary.contains("재설정된 뒤 다시 시도"), limited, "{raw}");
            assert_eq!(summary.contains("계정으로 전환"), limited, "{raw}");
            assert_eq!(summary.contains("!clear"), !limited, "{raw}");
            assert!(detail.contains(raw));
        }
    }

    #[test]
    fn codex_structured_quota_error_uses_verified_fallback_before_generic_error() {
        let now = Utc.with_ymd_and_hms(2026, 12, 13, 0, 0, 0).unwrap();
        let reset = now + chrono::Duration::hours(2);
        let ProviderErrorPresentation::Failure(response) = super::provider_error_presentation(
            "Codex",
            "The request exceeded a token limit",
            "usage_limit_exceeded",
            now,
            || Some(reset),
        ) else {
            panic!("account quota must not become a prompt-length failure");
        };
        assert!(response.contains("Codex 계정 사용량 한도에 도달했어요."));
        assert!(response.contains("2026-12-13 11:00:00 KST"));
        assert!(!response.contains("응답 내용 없이"));
        assert!(!response.contains("`!clear`"));
    }

    #[test]
    fn prompt_too_long_guard_selects_actionable_folded_presentation() {
        let ProviderErrorPresentation::PromptTooLong(response) = provider_error_presentation(
            "Codex",
            "request failed",
            "context_length_exceeded: private provider detail",
            Utc::now(),
        ) else {
            panic!("context-length errors must use prompt-too-long guidance");
        };

        assert!(response.starts_with("⚠️ 현재 대화가 provider의 컨텍스트 한도를 넘었어요."));
        assert!(response.contains("`/compact`"));
        assert!(response.contains("요청을 짧게"));
        assert!(response.contains("||**상세**\n```text\n__prompt too long__"));
        assert!(response.contains("Error: request failed"));
        assert!(response.contains("context_length_exceeded: private provider detail"));
        assert!(response.ends_with("```||"));
    }

    #[test]
    fn provider_error_guidance_folds_detail_and_suggests_recovery() {
        let ProviderErrorPresentation::Failure(response) = provider_error_presentation(
            "Codex",
            "request failed",
            "private stderr with ``` fence and || spoiler",
            Utc::now(),
        ) else {
            panic!("ordinary provider errors must not use prompt-too-long guidance");
        };

        assert!(response.starts_with("⚠️ provider가 응답을 완료하지 못했어요."));
        assert!(response.contains("다시 시도"));
        assert!(response.contains("`!clear`"));
        assert!(response.contains("||**상세**\n```text\nError: request failed"));
        assert!(response.ends_with("```||"));
        assert!(!response.contains("``` fence"));
        assert!(!response.contains("|| spoiler"));
    }

    #[test]
    fn provider_error_without_stderr_keeps_message_in_folded_detail() {
        let ProviderErrorPresentation::Failure(response) =
            provider_error_presentation("Codex", "bare provider failure", "", Utc::now())
        else {
            panic!("ordinary provider errors must not use prompt-too-long guidance");
        };

        assert!(response.contains("같은 요청을 다시 시도"));
        assert!(response.contains("||**상세**\n```text\nError: bare provider failure\n```||"));
        assert!(!response.contains("stderr:"));
    }
}

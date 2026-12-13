use super::truncate_str;
use crate::services::agent_recovery::detector::has_account_quota_marker;
use crate::services::discord::formatting::owner_error_response;
use crate::services::discord::turn_bridge::status_panel::provider_failure::PROVIDER_FAILURE_SUMMARY;
use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;
use std::fmt::Write as _;

mod quota_reset;

pub(super) enum ProviderErrorPresentation {
    PromptTooLong(String),
    Failure(String),
}

pub(super) fn provider_error_detail(message: &str, stderr: &str) -> String {
    if stderr.trim().is_empty() {
        format!("Error: {message}")
    } else {
        format!("Error: {message}\nstderr: {}", truncate_str(stderr, 500))
    }
}

pub(super) fn provider_error_presentation(
    provider_name: &str,
    message: &str,
    stderr: &str,
    now: DateTime<Utc>,
) -> ProviderErrorPresentation {
    let combined = format!("{message} {stderr}").to_lowercase();
    let prompt_too_long = combined.contains("prompt is too long")
        || combined.contains("prompt too long")
        || combined.contains("context_length_exceeded")
        || combined.contains("max_tokens")
        || combined.contains("context window")
        || combined.contains("token limit");
    let detail = provider_error_detail(message, stderr);

    if prompt_too_long {
        return ProviderErrorPresentation::PromptTooLong(
            super::super::super::response_delivery::prompt_too_long_guidance(&detail),
        );
    }

    let summary = if has_account_quota_marker(&combined) {
        let mut summary =
            format!("{PROVIDER_FAILURE_SUMMARY}\n{provider_name} 계정 사용량 한도에 도달했어요.");
        let reset = [message, stderr]
            .into_iter()
            .find_map(|error| quota_reset::from_error(provider_name, error, now));
        if let Some(reset) = reset {
            let reset = reset.with_timezone(&Seoul).format("%Y-%m-%d %H:%M:%S KST");
            let _ = write!(summary, "\n재설정 시각은 {reset}입니다.");
        }
        summary
    } else {
        format!(
            "{PROVIDER_FAILURE_SUMMARY}\n같은 요청을 다시 시도해 주세요. 문제가 반복되면 `!clear`로 세션을 초기화한 뒤 다시 보내 주세요."
        )
    };
    ProviderErrorPresentation::Failure(owner_error_response(&summary, &detail))
}

#[cfg(test)]
mod tests {
    use super::{ProviderErrorPresentation, Utc, provider_error_presentation};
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
            (ProviderKind::Claude, "request failed", "", None),
            (
                ProviderKind::Claude,
                "API Error: Server is temporarily limiting requests (not your usage limit) · The usage limit has been reached",
                "",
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
                assert!(!summary.contains("다시 시도"), "{response}");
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

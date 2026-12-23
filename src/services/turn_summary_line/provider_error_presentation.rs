use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;
use regex::Regex;
use std::{fmt::Write, sync::LazyLock};

use crate::domain::provider::ProviderKind;
use crate::domain::provider_error::{
    TEMPORARY_USAGE_LIMIT_MARKER, claude_result_error, has_account_quota_marker,
    is_codex_quota_code,
};

mod quota_reset;

pub const PROVIDER_FAILURE_SUMMARY: &str = "provider가 응답을 완료하지 못했어요.";

pub(super) const ACCOUNT_LIMIT_ACTION: &str =
    "한도가 재설정된 뒤 다시 시도하거나, 사용 가능한 다른 계정으로 전환해 주세요.";

pub fn explicit_account_limit(provider: &str, diagnostic: &str) -> bool {
    if provider == ProviderKind::Claude.display_name() {
        return claude_account_quota(diagnostic);
    }
    provider == ProviderKind::Codex.display_name()
        && diagnostic
            .split(|value: char| !(value.is_ascii_alphanumeric() || value == '_'))
            .any(is_codex_quota_code)
}

fn claude_account_quota(diagnostic: &str) -> bool {
    static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?x)\b(?:
            insufficient\s+quota
            | (?:quota|(?:usage|session|weekly|monthly|account|spending)\s+limit
                |(?:your|account(?:'s)?|organization(?:'s)?)\s+rate\s+limit)
              \s+(?:(?:has\s+been|is|was)\s+)?(?:exceeded|exhausted|reached|depleted)
            | (?:exceed(?:ed)?|hit|reached|exhausted)\s+(?:your|the)\s+
              (?:(?:current\s+)?quota|(?:(?:usage|rate|account(?:'s)?|organization(?:'s)?|session|weekly|monthly|spending)\s+)+limit)
            | (?:hit|reached|exceeded)\s+your\s+limit
            | rate\s+limit\s+exceeded\s+for\s+(?:your|this)\s+(?:account|organization)
        )\b").expect("valid Claude account limit pattern")
    });
    diagnostic
        .replace(['_', '-'], " ")
        .replace('’', "'")
        .split(TEMPORARY_USAGE_LIMIT_MARKER)
        .any(|part| {
            LIMIT.find_iter(part).any(|hit| {
                !part[..hit.start()]
                    .split_whitespace()
                    .next_back()
                    .is_some_and(|word| word == "not" || word.ends_with("n't"))
            })
        })
}

pub fn claude_failure(row: &serde_json::Value) -> Option<super::Outcome> {
    let limited = |text: &str| claude_account_quota(&text.to_lowercase());
    let is_quota = match row["type"].as_str()? {
        "assistant" if row["isApiErrorMessage"] == true => {
            row["isSidechain"] != true
                && row["message"]["stop_reason"] != "refusal"
                && row["message"]["content"].as_array().is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block["type"] == "text" && block["text"].as_str().is_some_and(limited)
                    })
                })
        }
        "result" => limited(&claude_result_error(row)?),
        _ => return None,
    };
    Some(if is_quota {
        super::Outcome::AccountLimited
    } else {
        super::Outcome::Failed
    })
}

pub fn quota_summary(
    provider: &str,
    message: &str,
    code: &str,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> Option<String> {
    let combined = format!("{message} {code}").to_lowercase();
    let claude = provider == ProviderKind::Claude.display_name();
    if !explicit_account_limit(provider, &combined)
        && (claude || !has_account_quota_marker(&combined))
    {
        return None;
    }
    let mut summary =
        format!("{PROVIDER_FAILURE_SUMMARY}\n{provider} 계정 사용량 한도에 도달했어요.");
    let reset = [message, code]
        .into_iter()
        .find_map(|err| quota_reset::from_error(provider, err, observed))
        .or_else(fallback);
    if let Some(reset) = reset {
        let reset = reset.with_timezone(&Seoul).format("%Y-%m-%d %H:%M:%S KST");
        let _ = write!(summary, "\n재설정 시각은 {reset}입니다.");
    }
    if claude {
        let _ = write!(summary, "\n{ACCOUNT_LIMIT_ACTION}");
    }
    Some(summary)
}

pub(crate) fn codex_terminal_notice(
    message: &str,
    code: &str,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> String {
    let summary = quota_summary(
        ProviderKind::Codex.display_name(),
        message,
        code,
        observed,
        fallback,
    );
    format!(
        "⚠️ {}",
        summary.as_deref().unwrap_or(PROVIDER_FAILURE_SUMMARY)
    )
}

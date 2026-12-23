use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;
use std::fmt::Write;

use crate::domain::provider::ProviderKind;
use crate::domain::provider_error::{
    claude_result_error, has_account_quota_marker, is_codex_quota_code,
};

mod quota_reset;

pub const PROVIDER_FAILURE_SUMMARY: &str = "provider가 응답을 완료하지 못했어요.";

pub(super) const ACCOUNT_LIMIT_ACTION: &str =
    "한도가 재설정된 뒤 다시 시도하거나, 사용 가능한 다른 계정으로 전환해 주세요.";

pub fn explicit_account_limit(provider: &str, diagnostic: &str) -> bool {
    if provider == ProviderKind::Claude.display_name() {
        return has_account_quota_marker(diagnostic);
    }
    codex_account_limit(provider, diagnostic)
}

fn codex_account_limit(provider: &str, diagnostic: &str) -> bool {
    provider == ProviderKind::Codex.display_name()
        && diagnostic
            .split(|value: char| !(value.is_ascii_alphanumeric() || value == '_'))
            .any(is_codex_quota_code)
}

pub fn claude_failure(row: &serde_json::Value) -> Option<super::Outcome> {
    let is_quota = match row["type"].as_str()? {
        "assistant" if row["isApiErrorMessage"] == true => {
            row["isSidechain"] != true
                && row["message"]["stop_reason"] != "refusal"
                && row["message"]["content"].as_array().is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block["type"] == "text"
                            && block["text"].as_str().is_some_and(has_account_quota_marker)
                    })
                })
        }
        "result" => has_account_quota_marker(&claude_result_error(row)?),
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
    let combined = format!("{message} {code}");
    let claude = provider == ProviderKind::Claude.display_name();
    if !has_account_quota_marker(&combined) && !codex_account_limit(provider, &combined) {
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

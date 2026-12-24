use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;
use std::fmt::Write;

use crate::domain::provider::ProviderKind;
use crate::domain::provider_error::{has_account_quota_marker, is_codex_quota_code};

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

pub fn provider_failure_summary(
    provider: &str,
    message: &str,
    code: &str,
    recorded_limit: Option<bool>,
    now: DateTime<Utc>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> Option<String> {
    let diagnostic = format!("{message} {code}").to_lowercase();
    let prompt_too_long = [
        "prompt is too long",
        "prompt too long",
        "context_length_exceeded",
        "max_tokens",
        "context window",
        "token limit",
    ]
    .iter()
    .any(|marker| diagnostic.contains(marker));
    if prompt_too_long
        && !recorded_limit.unwrap_or_else(|| explicit_account_limit(provider, &diagnostic))
    {
        return None;
    }
    Some(quota_summary(provider, message, code, recorded_limit, Some(now), fallback)
        .unwrap_or_else(|| format!("{PROVIDER_FAILURE_SUMMARY}\n같은 요청을 다시 시도해 주세요. 문제가 반복되면 `!clear`로 세션을 초기화한 뒤 다시 보내 주세요.")))
}

pub fn quota_summary(
    provider: &str,
    message: &str,
    code: &str,
    recorded_limit: Option<bool>,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> Option<String> {
    let combined = format!("{message} {code}");
    let claude = provider == ProviderKind::Claude.display_name();
    if !recorded_limit.unwrap_or_else(|| {
        has_account_quota_marker(&combined) || codex_account_limit(provider, &combined)
    }) {
        return None;
    }
    let mut summary =
        format!("{PROVIDER_FAILURE_SUMMARY}\n{provider} 계정 사용량 한도에 도달했어요.");
    let reset = [message, code]
        .into_iter()
        .find_map(|err| quota_reset::from_error(provider, err, observed))
        .or_else(|| if claude { None } else { fallback() });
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
        None,
        observed,
        fallback,
    );
    format!(
        "⚠️ {}",
        summary.as_deref().unwrap_or(PROVIDER_FAILURE_SUMMARY)
    )
}

use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;
use std::fmt::Write;

use crate::domain::provider::ProviderKind;
use crate::services::agent_recovery::detector::has_account_quota_marker;
use crate::services::codex_tui::rollout_index::summary_context::is_codex_quota_code;

mod quota_reset;

pub const PROVIDER_FAILURE_SUMMARY: &str = "provider가 응답을 완료하지 못했어요.";

fn codex_quota_code(provider: &str, diagnostic: &str) -> bool {
    provider == ProviderKind::Codex.display_name()
        && diagnostic
            .split(|value: char| !(value.is_ascii_alphanumeric() || value == '_'))
            .any(is_codex_quota_code)
}

pub fn prompt_context_limit(provider: &str, message: &str, code: &str) -> bool {
    let combined = format!("{message} {code}").to_lowercase();
    let prompt_too_long = combined.contains("prompt is too long")
        || combined.contains("prompt too long")
        || combined.contains("context_length_exceeded")
        || combined.contains("max_tokens")
        || combined.contains("context window")
        || combined.contains("token limit");
    prompt_too_long && !codex_quota_code(provider, &combined)
}

pub fn quota_summary(
    provider: &str,
    message: &str,
    code: &str,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> Option<String> {
    let combined = format!("{message} {code}").to_lowercase();
    if !codex_quota_code(provider, &combined) && !has_account_quota_marker(&combined) {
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

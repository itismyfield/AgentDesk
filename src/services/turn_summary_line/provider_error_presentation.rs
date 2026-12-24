use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;
use std::fmt::Write;

use super::cause_and_action;
use crate::domain::provider::ProviderKind;
use crate::domain::provider_error::{
    FailureCause, FailureEvidence, has_account_quota_marker, is_codex_quota_code,
};

mod quota_reset;

const PROVIDER_FAILURE_SUMMARY: &str = "provider가 응답을 완료하지 못했어요.";

pub(super) const ACCOUNT_LIMIT_ACTION: &str =
    "한도가 재설정된 뒤 다시 시도하거나, 사용 가능한 다른 계정으로 전환해 주세요.";

fn codex_account_limit(diagnostic: &str) -> bool {
    diagnostic
        .split(|value: char| !(value.is_ascii_alphanumeric() || value == '_'))
        .any(is_codex_quota_code)
}

fn quota_summary(
    message: &str,
    code: &str,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> Option<String> {
    let combined = format!("{message} {code}");
    if !has_account_quota_marker(&combined) && !codex_account_limit(&combined) {
        return None;
    }
    let provider = ProviderKind::Codex.display_name();
    let mut summary =
        format!("{PROVIDER_FAILURE_SUMMARY}\n{provider} 계정 사용량 한도에 도달했어요.");
    let reset = [message, code]
        .into_iter()
        .find_map(|err| quota_reset::from_error(err, observed))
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
    let summary = match FailureCause::from_code(code) {
        cause @ (FailureCause::Model | FailureCause::Authentication) => {
            cause_and_action(FailureEvidence::Recorded(cause).into())
                .map(|(cause, action)| format!("{cause} {action}"))
        }
        FailureCause::Limit | FailureCause::Other => {
            quota_summary(message, code, observed, fallback)
        }
    };
    format!(
        "⚠️ {}",
        summary.as_deref().unwrap_or(PROVIDER_FAILURE_SUMMARY)
    )
}

use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;
use serde_json::Value;

use crate::domain::provider::ProviderKind;
use crate::domain::provider_error::{
    FailureCause, has_account_quota_marker, is_codex_quota_code, is_codex_safety_block,
};

mod quota_reset;

const PROVIDER_FAILURE_SUMMARY: &str = "provider가 응답을 완료하지 못했어요.";

pub(super) fn cause_and_action(cause: FailureCause) -> Option<(&'static str, &'static str)> {
    match cause {
        FailureCause::Limit => Some((
            "계정 사용량 한도에 도달했어요.",
            "한도가 재설정된 뒤 다시 시도하거나, 사용 가능한 다른 계정으로 전환해 주세요.",
        )),
        FailureCause::Model => Some((
            "잠시 모델을 부르지 못했어요.",
            "같은 글을 다시 보내 주세요. 계속되면 `/model`에서 모델을 확인해 주세요.",
        )),
        FailureCause::Authentication => Some((
            "계정 인증에 실패했어요.",
            "계정에 다시 로그인한 뒤 같은 요청을 보내 주세요.",
        )),
        FailureCause::Other => None,
    }
}

pub(crate) fn reset_notice(reset: DateTime<Utc>) -> String {
    let reset = reset.with_timezone(&Seoul).format("%Y-%m-%d %H:%M:%S KST");
    format!("\n재설정 시각은 {reset}입니다.")
}

pub(crate) fn claude_quota_reset(
    row: &Value,
    observed: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    row["message"]["content"]
        .as_array()?
        .iter()
        .filter_map(|block| block["text"].as_str())
        .find_map(|text| quota_reset::from_error(text, observed))
}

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
        summary.push_str(&reset_notice(reset));
    }
    Some(summary)
}

pub(crate) fn codex_terminal_notice(
    message: &str,
    code: &str,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> String {
    if is_codex_safety_block(code) {
        return "⚠️ Codex 안전 검토로 응답이 차단되었어요. 요청 내용을 검토한 뒤 다시 보내 주세요."
            .to_owned();
    }
    let summary = match FailureCause::from_code(code) {
        cause @ (FailureCause::Model | FailureCause::Authentication) => {
            cause_and_action(cause).map(|(cause, action)| format!("{cause} {action}"))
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

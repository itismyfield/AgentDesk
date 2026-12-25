use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;

use crate::domain::provider::ProviderKind;
use crate::domain::provider_error::{FailureCause, has_account_quota_marker, is_codex_quota_code};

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
        FailureCause::Conversation => Some((
            "이어 온 대화를 모델에 더 보낼 수 없어요.",
            "`/clear`로 새 대화를 시작한 뒤 다시 보내 주세요.",
        )),
        FailureCause::Safety => Some((
            "안전 검토로 응답이 차단되었어요.",
            "요청 내용을 검토한 뒤 다시 보내 주세요.",
        )),
        FailureCause::Other => None,
    }
}

pub(crate) fn failure_notice(
    provider: &ProviderKind,
    cause: FailureCause,
    reset: Option<DateTime<Utc>>,
) -> String {
    match cause_and_action(cause) {
        Some((_, action)) if cause == FailureCause::Limit => {
            format!("{}\n{action}", quota_summary(provider, reset))
        }
        Some((summary, action)) if cause == FailureCause::Safety => {
            format!("{} {summary} {action}", provider.display_name())
        }
        Some((cause, action)) => format!("{cause} {action}"),
        None => PROVIDER_FAILURE_SUMMARY.to_owned(),
    }
}

fn quota_summary(provider: &ProviderKind, reset: Option<DateTime<Utc>>) -> String {
    let provider = provider.display_name();
    let mut summary = format!("{provider} 계정 사용량 한도에 도달했어요.");
    if let Some(reset) = reset {
        summary.push_str(&reset_notice(reset));
    }
    summary
}

pub(crate) fn claude_limit_reset(row: &serde_json::Value) -> Option<DateTime<Utc>> {
    let observed = row["timestamp"].as_str().and_then(|at| at.parse().ok());
    row["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .chain(
            row["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str),
        )
        .chain(row["result"].as_str())
        .find_map(|text| quota_reset::from_error(text, observed))
}

pub(crate) fn reset_notice(reset: DateTime<Utc>) -> String {
    let reset = reset.with_timezone(&Seoul).format("%Y-%m-%d %H:%M:%S KST");
    format!("\n재설정 시각은 {reset}입니다.")
}

fn codex_account_limit(diagnostic: &str) -> bool {
    diagnostic
        .split(|value: char| !(value.is_ascii_alphanumeric() || value == '_'))
        .any(is_codex_quota_code)
}

fn codex_quota_summary(
    message: &str,
    code: &str,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> Option<String> {
    let combined = format!("{message} {code}");
    if !has_account_quota_marker(&combined) && !codex_account_limit(&combined) {
        return None;
    }
    let reset = [message, code]
        .into_iter()
        .find_map(|err| quota_reset::from_error(err, observed))
        .or_else(fallback);
    let summary = quota_summary(&ProviderKind::Codex, reset);
    Some(format!("{PROVIDER_FAILURE_SUMMARY}\n{summary}"))
}

pub(crate) fn codex_terminal_notice(
    message: &str,
    code: &str,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> String {
    let summary = match FailureCause::from_code(code) {
        FailureCause::Limit | FailureCause::Other => {
            codex_quota_summary(message, code, observed, fallback)
                .unwrap_or_else(|| PROVIDER_FAILURE_SUMMARY.to_owned())
        }
        cause => failure_notice(&ProviderKind::Codex, cause, None),
    };
    format!("⚠️ {summary}")
}

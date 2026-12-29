use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;

use crate::domain::provider::ProviderKind;
use crate::domain::provider_error::FailureCause;

mod quota_reset;

const PROVIDER_FAILURE_SUMMARY: &str = "답을 끝까지 받지 못했어요. 잠시 뒤 다시 보내 주세요.";

pub(super) fn cause_and_action(cause: FailureCause) -> Option<(&'static str, &'static str)> {
    match cause {
        FailureCause::Limit => Some((
            "계정 사용량 한도에 도달했어요.",
            "한도가 재설정될 때까지 기다리거나, 사용 가능한 다른 계정으로 전환해 주세요.",
        )),
        FailureCause::Model => Some((
            "잠시 모델을 부르지 못했어요.",
            "같은 글을 다시 보내 주세요. 계속되면 `/model`에서 모델을 확인해 주세요.",
        )),
        FailureCause::Authentication => Some((
            "계정 인증에 실패했어요.",
            "계정에 다시 로그인한 뒤 같은 요청을 보내 주세요.",
        )),
        FailureCause::Connection => Some((
            "모델 서버에 연결하지 못했어요.",
            "잠시 뒤 같은 요청을 다시 보내 주세요.",
        )),
        FailureCause::Conversation => Some((
            "이어 온 대화를 모델에 더 보낼 수 없어요.",
            "`/clear`로 새 대화를 시작한 뒤 다시 보내 주세요.",
        )),
        FailureCause::Safety => Some((
            "안전 검토로 답변이 멈췄어요.",
            "요청 내용을 고쳐서 다시 보내 주세요.",
        )),
        FailureCause::Other => None,
    }
}

pub fn failure_notice(
    provider: &ProviderKind,
    cause: FailureCause,
    reset: Option<DateTime<Utc>>,
) -> String {
    match cause_and_action(cause) {
        Some((_, action)) if cause == FailureCause::Limit => {
            format!("{}\n{action}", quota_summary(provider, reset))
        }
        Some((cause, action)) => format!("{cause} {action}"),
        None => PROVIDER_FAILURE_SUMMARY.to_owned(),
    }
}

fn quota_summary(_provider: &ProviderKind, reset: Option<DateTime<Utc>>) -> String {
    let mut summary = String::from("계정 사용량 한도에 도달했어요.");
    if let Some(reset) = reset {
        summary.push_str(&reset_notice(reset));
    }
    summary
}

pub(crate) fn reset_notice(reset: DateTime<Utc>) -> String {
    let reset = reset.with_timezone(&Seoul).format("%Y-%m-%d %H:%M:%S KST");
    format!("\n재설정 시각은 {reset}이에요.")
}

pub(crate) fn codex_terminal_notice(
    diagnostics: [&str; 2],
    cause: FailureCause,
    observed: Option<DateTime<Utc>>,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> String {
    match cause {
        FailureCause::Limit => {
            let reset = diagnostics
                .into_iter()
                .find_map(|err| quota_reset::from_error(err, observed))
                .or_else(fallback);
            failure_notice(&ProviderKind::Codex, cause, reset)
        }
        cause => failure_notice(&ProviderKind::Codex, cause, None),
    }
}

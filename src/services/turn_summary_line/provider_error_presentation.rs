use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;

use crate::domain::provider_error::FailureCause;

mod quota_reset;

const PROVIDER_FAILURE_SUMMARY: &str = "답을 끝까지 받지 못했어요. 잠시 뒤 다시 보내 주세요.";
pub const ROUTINE_ANSWER_RETRYING_NOTICE: &str =
    "답변을 만드는 중 오류가 나 같은 대화에서 답만 한 번 다시 시도하고 있어요.";
const ROUTINE_ANSWER_FINAL_FAILURE_RETRIED: &str = "답변을 만드는 중 오류가 나 같은 대화에서 답만 한 번 다시 시도했지만 최종 실패했어요. 끝난 일을 확인하고 답만 다시 요청해 주세요.";
const ROUTINE_ANSWER_FINAL_FAILURE: &str =
    "예약 답변을 만드는 중 오류가 나 최종 실패했어요. 끝난 일을 확인하고 답만 다시 요청해 주세요.";

pub fn routine_failure_notice(
    retried: bool,
    cause: FailureCause,
    reset: Option<DateTime<Utc>>,
) -> String {
    match cause {
        FailureCause::Limit
        | FailureCause::Authentication
        | FailureCause::Safety
        | FailureCause::Conversation => {
            format!(
                "{} 예약 답변이 최종 실패했어요.",
                failure_notice(cause, reset)
            )
        }
        FailureCause::Model | FailureCause::Connection | FailureCause::Other => if retried {
            ROUTINE_ANSWER_FINAL_FAILURE_RETRIED
        } else {
            ROUTINE_ANSWER_FINAL_FAILURE
        }
        .to_owned(),
    }
}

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

pub fn failure_notice(cause: FailureCause, reset: Option<DateTime<Utc>>) -> String {
    match cause_and_action(cause) {
        Some((summary, action)) if cause == FailureCause::Limit => {
            let time = reset.map(reset_notice).unwrap_or_default();
            format!("{summary}{time}\n{action}")
        }
        Some((cause, action)) => format!("{cause} {action}"),
        None => PROVIDER_FAILURE_SUMMARY.to_owned(),
    }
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
            failure_notice(cause, reset)
        }
        cause => failure_notice(cause, None),
    }
}

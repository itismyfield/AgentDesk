use crate::domain::provider_error::{FailureCause, FailureEvidence};
use chrono::{DateTime, Utc};
use chrono_tz::Asia::Seoul;

mod provider_error_presentation;
pub use provider_error_presentation::failure_notice;
pub(crate) use provider_error_presentation::{codex_terminal_notice, reset_notice};
pub mod quota;
pub mod recovery;

pub const NEW_CHAT_TITLE: &str = "새 대화";
pub const INTERRUPTED_TITLE: &str = "답변 중단";
pub const UNCONFIRMED_TITLE: &str = "접수 여부 미확인";
pub const INTERRUPTED_MARK: &str =
    "작업이 끝나 답변이 멈췄어요. 이어서 진행하려면 새 글을 보내 주세요.";
pub const CANCELLED_MARK: &str = "답변을 멈췄어요. 실행 중이던 명령은 남아 있을 수 있어요. 이어 쓴 글이 다시 대기 중이면 바로 이어서 처리해요.";
pub(crate) fn cancelled_with_delegation(notice: Option<&str>, official: bool) -> String {
    let detail = if official {
        "맡긴 일도 함께 멈췄어요."
    } else {
        "맡긴 일은 계속 돌고, 성공하면 답이 와요."
    };
    format!("{} {detail}", notice.unwrap_or(CANCELLED_MARK))
}
pub const FAILED_MARK: &str = "-# 답변 실행 실패";
pub const CLAUDE_MODEL_NOTICE: &str =
    "모델을 찾지 못했어요. `/model`에서 모델을 고른 뒤 다시 보내 주세요.";

pub fn stopped_commands(n: u64) -> String {
    format!(
        "답변을 멈췄어요. 이 대화에서 돌던 명령 {n}개도 함께 멈췄어요. 이어 쓴 글이 다시 대기 중이면 바로 이어서 처리해요."
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Outcome {
    Completed,
    Cancelled,
    Failed,
    InputRejected,
    AccountLimited,
    ModelUnavailable,
    AuthenticationFailed,
    ConnectionFailed,
    Interrupted,
}

impl From<FailureEvidence> for Outcome {
    fn from(failure: FailureEvidence) -> Self {
        let (FailureEvidence::Recorded(cause) | FailureEvidence::Diagnostic(cause)) = failure
        else {
            return Self::Failed;
        };
        match cause {
            FailureCause::Limit => Self::AccountLimited,
            FailureCause::Model => Self::ModelUnavailable,
            FailureCause::Authentication => Self::AuthenticationFailed,
            FailureCause::Connection => Self::ConnectionFailed,
            _ => Self::Failed,
        }
    }
}

#[derive(Default)]
pub struct Model<'a> {
    pub name: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub fast: bool,
    pub ultracode_requested: bool,
}

#[derive(Default)]
pub struct Footer<'a> {
    pub cancelled_notice: Option<&'a str>,
    pub elapsed_ms: Option<u64>,
    pub started: Option<DateTime<Utc>>,
    pub ended: Option<DateTime<Utc>>,
    pub model: Model<'a>,
    pub context_pct: Option<u8>,
    pub quota: Option<quota::Quota>,
}

impl Footer<'_> {
    pub(crate) fn render_with_usage(
        mut self,
        outcome: Outcome,
        usage: Option<(u128, u64)>,
    ) -> String {
        self.context_pct = usage.and_then(|(used, window)| {
            let window: u128 = window.into();
            (used.min(window) * 100)
                .checked_div(window)
                .map(|pct| pct as u8)
        });
        render(outcome, self)
    }
}

pub(crate) fn model_name(raw: &str) -> Option<&str> {
    let name = raw.trim();
    (name.len() <= 64
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" -._/+:@[]".contains(&byte)))
    .then_some(name)
}

pub(crate) fn claude_model_name(id: &str) -> String {
    let digits = |part: &str, lengths: std::ops::RangeInclusive<usize>| {
        lengths.contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    let parts = id.split('-').collect::<Vec<_>>();
    if let ["claude", family, major, minor, date @ ..] = parts.as_slice()
        && let Some(initial) = family.chars().next().filter(char::is_ascii_lowercase)
        && digits(major, 1..=2)
        && digits(minor, 1..=2)
        && (date.is_empty() || matches!(date, [date] if digits(date, 8..=8)))
    {
        let initial = initial.to_ascii_uppercase();
        return format!("{initial}{} {major}.{minor}", &family[1..]);
    }
    id.to_owned()
}

fn effort_name(raw: &str) -> Option<&str> {
    let effort = raw.trim();
    (!effort.is_empty()
        && effort.len() <= 16
        && effort
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    .then_some(effort)
}

impl Outcome {
    fn cause(self) -> FailureCause {
        match self {
            Self::AccountLimited => FailureCause::Limit,
            Self::ModelUnavailable => FailureCause::Model,
            Self::AuthenticationFailed => FailureCause::Authentication,
            Self::ConnectionFailed => FailureCause::Connection,
            Self::Completed
            | Self::Cancelled
            | Self::Interrupted
            | Self::Failed
            | Self::InputRejected => FailureCause::Other,
        }
    }
}

pub fn render(outcome: Outcome, footer: Footer<'_>) -> String {
    let name = footer.model.name.and_then(model_name);
    let effort = footer.model.effort.and_then(effort_name);
    let ultra =
        (footer.model.ultracode_requested && effort != Some("ultra")).then_some("ultra 설정");
    let modes = [effort, ultra, footer.model.fast.then_some("fast")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    let mut line = match outcome {
        Outcome::Completed if footer.elapsed_ms.is_some() => "-# ⏱️",
        Outcome::Completed
            if footer.context_pct.is_none() && name.is_none() && modes.is_empty() =>
        {
            "-# ✅ 완료"
        }
        Outcome::Completed => "-# ✅",
        Outcome::Cancelled => footer.cancelled_notice.unwrap_or(CANCELLED_MARK),
        Outcome::Interrupted => INTERRUPTED_MARK,
        Outcome::Failed
        | Outcome::InputRejected
        | Outcome::AccountLimited
        | Outcome::ModelUnavailable
        | Outcome::AuthenticationFailed
        | Outcome::ConnectionFailed => FAILED_MARK,
    }
    .to_string();

    if outcome != Outcome::Completed
        && (footer.elapsed_ms.is_some()
            || footer.ended.is_some()
            || name.is_some()
            || !modes.is_empty()
            || footer.context_pct.is_some())
    {
        line.push_str("\n-# 작업 정보");
    }
    if let Some(milliseconds) = footer.elapsed_ms {
        line.push_str(if outcome == Outcome::Completed {
            " "
        } else {
            " · "
        });
        line.push_str(&elapsed(milliseconds));
    }
    if let Some(ended) = footer.ended {
        let ended = ended.with_timezone(&Seoul);
        let date_changed = footer.started.is_some_and(|started| {
            started.with_timezone(&Seoul).date_naive() != ended.date_naive()
        });
        let format = if date_changed { "%m/%d %H:%M" } else { "%H:%M" };
        line.push_str(&format!(" ({})", ended.format(format)));
    }
    if let Some(name) = name {
        line.push_str(&format!(" · {name}"));
    }
    if !modes.is_empty() {
        if name.is_some() {
            line.push_str(&format!(" ({modes})"));
        } else {
            line.push_str(&format!(" · {modes}"));
        }
    }
    if let Some(percent) = footer.context_pct {
        let label = if outcome == Outcome::Completed {
            "📦"
        } else {
            "사용량"
        };
        line.push_str(&format!(" · {label} {}%", percent.min(100)));
    }
    if outcome == Outcome::Completed
        && (footer.elapsed_ms.is_some() || footer.ended.is_some())
        && let Some(quota) = footer.quota
    {
        quota.append(&mut line);
    }
    if outcome == Outcome::ModelUnavailable {
        line.push_str(&format!("\n{CLAUDE_MODEL_NOTICE}"));
    } else if let Some((cause, action)) =
        provider_error_presentation::cause_and_action(outcome.cause())
    {
        line.push_str(&format!("\n{cause} {action}"));
    }
    line
}

fn elapsed(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    if seconds < 60 {
        format!("{seconds}초")
    } else if seconds < 3600 {
        let minutes = seconds / 60;
        match seconds % 60 {
            0 => format!("{minutes}분"),
            remainder => format!("{minutes}분 {remainder}초"),
        }
    } else {
        format!("{}시간 {}분", seconds / 3600, seconds % 3600 / 60)
    }
}

#[cfg(test)]
#[path = "turn_summary_line_tests.rs"]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub fn assert_completed_footer(footer: &str) {
    let mut lines = footer.lines();
    let first = lines.next().expect("completed footer");
    let time = r"(?:[01][0-9]|2[0-3]):[0-5][0-9]";
    let day_time = format!(r"(?:0[1-9]|1[0-2])/(?:0[1-9]|[12][0-9]|3[01]) {time}");
    let percent = r"(?:100|[1-9]?[0-9])%";
    let mode = r"[A-Za-z0-9-]{1,16}";
    let name = r"[A-Za-z0-9][A-Za-z0-9 ._+/\-:@\[\]]{0,63}";
    let shape = format!(
        concat!(
            r"\A-# ⏱️ (?:[0-9]+초|[0-9]+분(?: [0-9]+초)?|[0-9]+시간 [0-9]+분)",
            r" \((?:{0}|{1})\)(?: · (?:{2}(?: \({3}(?:, ultra 설정)?(?:, fast)?\))?|{3}, fast))?",
            r"(?: · 📦 {4})?\z"
        ),
        time, day_time, name, mode, percent
    );
    assert!(
        regex::Regex::new(&shape).unwrap().is_match(first),
        "{footer:?}"
    );
    if let Some(quota) = lines.next() {
        let left = r"(?:[1-9][0-9]*d (?:1?[0-9]|2[0-3])h|(?:1?[0-9]|2[0-3])h [1-5]?[0-9]m)";
        let five = format!(r"5h {percent}(?: \({left}, {time}\))?");
        let seven = format!(r"7d {percent}(?: \({left}, {day_time}\))?");
        let fable = format!("Fable {seven}");
        let shape = format!(
            r"\A-# (?:{five}(?: · {seven})?(?: · {fable})?|{seven}(?: · {fable})?|{fable})\z"
        );
        assert!(
            regex::Regex::new(&shape).unwrap().is_match(quota) && quota.ends_with(')'),
            "{footer:?}"
        );
    }
    assert_eq!(lines.next(), None, "{footer:?}");
}

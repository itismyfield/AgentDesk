use std::collections::BTreeSet;
use std::future::Future;

use crate::domain::ids::MessageId;

pub const SESSION_CLEARED_RESPONSE: &str = "대화 세션을 초기화했어요.";
use crate::services::turn_orchestrator::ClearChannelResult;

const RETRY_FAILED: &str =
    "일부 저장은 한 번 더 시도해도 실패했어요. 재시작 후 버린 글이나 이전 세션이 복원될 수 있어요.";
const RETRY_LANDED: &str = "일부 저장은 첫 실패 후 재시도로 마쳤어요.";
const HOSTED_CLEANUP_UNCONFIRMED: &str =
    "일부 정리를 완료하지 못했어요. 재시작 후 대기 중인 글이나 이전 세션이 복원될 수 있어요.";
const STOP_UNCONFIRMED: &str = "실행 중이던 턴의 종료를 확인하지 못했어요.";
const TRANSITION_BUSY: &str = "세션 작업이 끝나길 기다리지 않고 초기화했어요.";
const HOSTED_TRANSITION_BUSY: &str = "진행 중인 세션 작업의 완료를 확인하지 못했어요.";
const END_UNCONFIRMED: &str = "이전 세션 프로세스 종료를 확인하지 못했어요.";
const TURN_CONTINUES: &str = "대화 초기화 미완료 · 현재 턴이 계속 실행 중이에요. 종료를 기다리거나 잠시 후 /clear를 다시 실행해 주세요.";
const COUNT_UNKNOWN: &str = "대기 중인 글 수를 확인하지 못했어요.";
const QUEUE_READ_ONLY: &str =
    "읽기 전용인 입력 보관 파일은 비우지 않았어요. 보존한 원문은 호환 복구 도구로 확인해 주세요.";

#[derive(Debug, PartialEq, Eq)]
pub enum ExecutionCleanup {
    Held(String),
    Pending(String),
    Retired,
    Superseded,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
pub struct RemoteClear {
    pub cleared: bool,
    pub refused: bool,
    pub(super) notice: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ClearReport {
    pub remote: Option<RemoteClear>,
    pub channel_id: u64,
    pub execution: Option<ExecutionCleanup>,
    pub conversation_reset: bool,
    pub retried: Vec<&'static str>,
    pub failed: Vec<&'static str>,
    pub transition_busy: bool,
    pub turn_removed: bool,
    pub turn_continues: bool,
    pub stop_unconfirmed: bool,
    pub end_unconfirmed: bool,
    pub selector_only: bool,
    pub previous_session_unconfirmed: bool,
    pub discarded: Option<BTreeSet<MessageId>>,
    pub native_completion: Option<bool>,
}

impl ClearReport {
    #[cfg(any(unix, test))]
    pub fn from_native(
        progress: &crate::services::turn_orchestrator::native_settlement::ClearProgress,
    ) -> Self {
        use crate::services::turn_orchestrator::native_settlement::SelectorResult;

        let confirmed = progress.confirmed();
        let superseded = progress.selector_result() == Some(SelectorResult::Superseded);
        let reset = confirmed && !superseded;
        Self {
            execution: superseded.then_some(ExecutionCleanup::Superseded),
            conversation_reset: reset,
            turn_removed: reset && progress.fence().episode.is_some(),
            native_completion: Some(confirmed),
            discarded: progress
                .discarded_waiting()
                .map(|ids| ids.into_iter().map(MessageId::new).collect()),
            ..Default::default()
        }
    }

    pub fn stopped_turn(&self) -> bool {
        self.turn_removed && !self.stop_unconfirmed
    }

    pub fn failed_writes(&self) -> Vec<String> {
        self.failed.iter().map(|what| what.to_string()).collect()
    }

    pub fn discarded_count(&self) -> Option<usize> {
        self.discarded.as_ref().map(BTreeSet::len)
    }

    pub fn confirmed(&self) -> bool {
        !self.selector_only && self.selector_cleared()
    }

    pub(in crate::services::chat) fn selector_cleared(&self) -> bool {
        if let Some(remote) = &self.remote {
            return remote.cleared;
        }
        self.native_completion != Some(false)
            && !self.previous_session_unconfirmed
            && self.failed.is_empty()
            && self.discarded.is_some()
            && !self.transition_busy
            && !self.stop_unconfirmed
            && !self.end_unconfirmed
            && matches!(self.execution, None | Some(ExecutionCleanup::Retired))
    }

    pub fn warning(&self) -> Option<String> {
        let kept = self
            .failed
            .contains(&"queue_read_only")
            .then_some(QUEUE_READ_ONLY);
        let other_failed = self
            .failed
            .iter()
            .any(|what| !matches!(*what, "queue_read_only" | "native_clear"));
        let saved = match (!other_failed, self.retried.is_empty()) {
            (false, _) if self.execution.is_some() => Some(HOSTED_CLEANUP_UNCONFIRMED),
            (false, _) => Some(RETRY_FAILED),
            (true, false) => Some(RETRY_LANDED),
            (true, true) => None,
        };
        use ExecutionCleanup::*;
        let busy = self.transition_busy.then_some(match &self.execution {
            Some(Held(_) | Pending(_)) => HOSTED_TRANSITION_BUSY,
            _ => TRANSITION_BUSY,
        });
        let stop = self.stop_unconfirmed.then_some(STOP_UNCONFIRMED);
        let end = (self.end_unconfirmed || self.selector_only).then_some(END_UNCONFIRMED);
        let previous = self
            .previous_session_unconfirmed
            .then_some("직전 세션 식별값을 확인하지 못했어요.");
        let running = self.turn_continues.then_some(TURN_CONTINUES);
        let causes: Vec<&str> = [kept, saved, busy, stop, end, previous, running]
            .into_iter()
            .flatten()
            .collect();
        (!causes.is_empty()).then(|| format!("⚠️ {}", causes.join(" ")))
    }

    pub fn note_previous_session_error(&mut self, error: &str) {
        tracing::warn!(%error, "clear could not capture the previous provider session");
        self.previous_session_unconfirmed = true;
    }

    pub fn reply(&self) -> String {
        if let Some(remote) = &self.remote {
            return remote.notice.clone();
        }
        if self.failed.contains(&"queue_read_only") {
            return self.warning().unwrap_or_default();
        }
        use super::super::channel_settings::notices::SESSION_CHANGED;
        use ExecutionCleanup::*;
        let count = self.discarded.as_ref().map(|ids| ids.len());
        let mut lines = match count {
            Some(0) => Vec::new(),
            Some(n) => vec![format!("대기 중인 글 {n}개를 비웠어요.")],
            None => vec![COUNT_UNKNOWN.into()],
        };
        let retry = "잠시 후 /clear를 다시 실행해 주세요.";
        let pending = "세션 정리를 아직 확인하지 못했어요.";
        match &self.execution {
            _ if self.turn_continues => lines.push(TURN_CONTINUES.into()),
            _ if self.native_completion == Some(false) => lines.push(format!("{pending} {retry}")),
            Some(Superseded) => lines.push(format!("{SESSION_CHANGED} 초기화하지 않았어요.")),
            Some(Held(_) | Pending(_)) => {
                if self.conversation_reset && count.is_some() {
                    lines.insert(0, "대화는 초기화했어요.".into());
                }
                let reason = match &self.execution {
                    Some(Held(_)) => "이전 실행 정리를 마치지 못했어요.",
                    _ => "이전 실행은 끝났지만 정리가 남아 있어요.",
                };
                lines.push(format!("{reason} {retry}"));
            }
            Some(Retired) if !self.failed.is_empty() || count.is_none() => {
                lines.push("이전 실행을 정리했어요.".into());
            }
            None if count.is_none_or(|n| n == 0 && self.end_unconfirmed) => {
                lines.push(pending.into())
            }
            _ => lines.insert(0, SESSION_CLEARED_RESPONSE.into()),
        }
        if self.turn_continues || self.native_completion == Some(false) {
            return lines.join("\n");
        }
        if let Some(warning) = self.warning() {
            lines.push(warning);
        }
        lines.join("\n")
    }

    pub fn absorb(&mut self, cleared: &ClearChannelResult) {
        self.turn_removed = cleared.removed_token.is_some();
        self.retried.extend_from_slice(&cleared.persistence.retried);
        self.failed.extend_from_slice(&cleared.persistence.failed);
        let counted = !cleared.persistence.count_unknown && cleared.persistence.failed.is_empty();
        self.discarded = counted.then(|| {
            let not_waiting = &cleared.persistence.not_waiting;
            let retained = &cleared.retained_message_ids;
            let mut ids = self.discarded.take().unwrap_or_default();
            ids.extend(
                cleared
                    .discarded_message_ids
                    .iter()
                    .filter(|id| !not_waiting.contains(id) && !retained.contains(id))
                    .copied(),
            );
            ids
        });
    }

    pub fn excluding(mut self, command: MessageId) -> Self {
        if let Some(ids) = self.discarded.as_mut() {
            ids.remove(&command);
        }
        self
    }

    pub fn fail(&mut self, what: &'static str, error: &str) {
        tracing::error!(channel_id = self.channel_id, what, %error, "clear write not landed");
        self.failed.push(what);
    }

    pub async fn attempt<T, F, Fut>(&mut self, what: &'static str, mut write: F) -> Option<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = anyhow::Result<T>>,
    {
        let first = match write().await {
            Ok(value) => return Some(value),
            Err(error) => error,
        };
        tracing::warn!(what, error = %first, "clear write failed; retrying once");
        match write().await {
            Ok(value) => {
                self.retried.push(what);
                Some(value)
            }
            Err(error) => {
                self.fail(what, &error.to_string());
                None
            }
        }
    }
}

#[cfg(test)]
#[path = "hosted_report_tests.rs"]
mod hosted_report_tests;

#[cfg(test)]
mod read_only_tests {
    use super::*;
    #[test]
    fn read_only_clear_reports_preserved_original_instead_of_retry_or_success() {
        let report = ClearReport {
            failed: vec!["queue_read_only"],
            ..Default::default()
        };
        assert_eq!(report.reply(), format!("⚠️ {QUEUE_READ_ONLY}"));
        assert_eq!(report.warning(), Some(format!("⚠️ {QUEUE_READ_ONLY}")));
        let mut report = report;
        report.stop_unconfirmed = true;
        assert!(report.reply().contains(STOP_UNCONFIRMED));
    }
}

#[cfg(test)]
#[path = "clear_count_tests.rs"]
mod clear_count_tests;

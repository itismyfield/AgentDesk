//! What a committed user clear reports: the cleared notice, the waiting messages it discarded, and
//! one warning line naming every write, kept file, wait, stop or session end it could not confirm.

use std::collections::BTreeSet;
use std::future::Future;

use poise::serenity_prelude::MessageId;

use super::super::SESSION_CLEARED_RESPONSE;
use crate::services::turn_orchestrator::ClearChannelResult;

const RETRY_FAILED: &str = "일부 저장을 한 번 재시도했지만 완료하지 못했어요. 재시작 후 버린 메시지나 이전 세션이 복원될 수 있어요.";
const RETRY_LANDED: &str = "일부 저장이 처음에 실패했지만 재시도로 완료했어요.";
const HERDR_CLEANUP_UNCONFIRMED: &str =
    "일부 정리를 완료하지 못했어요. 재시작 후 대기 메시지나 이전 세션이 복원될 수 있어요.";
const STOP_UNCONFIRMED: &str = "실행 중이던 턴의 종료를 확인하지 못했어요.";
const TRANSITION_BUSY: &str = "진행 중이던 세션 작업이 끝나기를 기다리지 않고 초기화했어요.";
const HERDR_TRANSITION_BUSY: &str = "진행 중인 세션 작업의 완료를 확인하지 못했어요.";
const END_UNCONFIRMED: &str = "이전 세션 프로세스의 종료를 확인하지 못했어요.";
const COUNT_UNKNOWN: &str = "대기 메시지 수를 확인하지 못했어요.";
const QUEUE_READ_ONLY: &str = "입력 보관 파일은 읽기 전용이라 비우지 않았어요. 원문을 보존했으며 호환되는 복구 도구로 확인해야 해요.";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExecutionCleanup {
    Held(String),
    Pending(String),
    Retired,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(in crate::services::discord) struct ClearReport {
    pub(super) execution: Option<ExecutionCleanup>,
    /// The durable next-launch fence was stored, independently of the old process cleanup.
    pub(super) conversation_reset: bool,
    /// Writes whose retry landed.
    pub(super) retried: Vec<&'static str>,
    /// Writes that never landed; a restart may restore what they would have removed.
    pub(super) failed: Vec<&'static str>,
    /// The session transition stayed held past its wait, so the clear went ahead without it.
    pub(super) transition_busy: bool,
    pub(super) turn_removed: bool,
    pub(super) stop_unconfirmed: bool,
    pub(super) end_unconfirmed: bool,
    pub(super) previous_session_unconfirmed: bool,
    /// The waiting messages the clear discarded; `None` when the mailbox could not say.
    pub(super) discarded: Option<BTreeSet<MessageId>>,
    pub(super) native_completion: Option<bool>,
}

#[cfg(unix)]
pub(super) async fn acknowledge_native_selector(
    pool: &sqlx::PgPool,
    store: &mut crate::services::turn_orchestrator::native_settlement::ChannelStore,
    token_hash: &str,
    channel: u64,
) -> Result<bool, String> {
    use crate::db::dispatched_sessions::rotation_selector::{
        SelectorClear, SelectorSnapshot, clear_absent_selector_pg, clear_selector_pg,
    };
    use crate::services::turn_orchestrator::native_settlement::{
        ClearAck, ClearEvent, SelectorExpectation, SelectorResult,
    };
    let state = store.settlement();
    let clear = state.clear_fence().ok_or("native clear fence missing")?;
    if clear.selector_result().is_some() {
        return Ok(true);
    }
    if !state.clear_removal_ready() || state.channel() != channel {
        return Ok(false);
    }
    let request = clear.fence().request;
    let status = match &clear.fence().selector {
        SelectorExpectation::VerifiedAbsent => {
            if !clear_absent_selector_pg(pool, token_hash, channel, request).await? {
                return Ok(false);
            }
            SelectorResult::VerifiedAbsent
        }
        SelectorExpectation::Captured(value) => {
            let snapshot: SelectorSnapshot =
                serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
            if !snapshot.matches_scope("claude", token_hash, channel) {
                return Ok(false);
            }
            match clear_selector_pg(pool, &snapshot, request).await? {
                SelectorClear::Cleared => SelectorResult::Reset,
                SelectorClear::Superseded => SelectorResult::Superseded,
                SelectorClear::Changed | SelectorClear::Unconfirmed => return Ok(false),
            }
        }
    };
    let permit = state
        .clear_permit()
        .ok_or("native selector clear permit missing")?;
    store
        .commit_clear(ClearEvent::Ack(permit, ClearAck::Selector(status)))
        .await
        .map_err(|error| format!("{error:?}"))?;
    Ok(true)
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
            execution: superseded.then(|| {
                ExecutionCleanup::Held("현재 세션은 이미 바뀌어 초기화하지 않았어요.".into())
            }),
            conversation_reset: reset,
            turn_removed: reset && progress.fence().episode.is_some(),
            native_completion: Some(confirmed),
            discarded: progress
                .discarded()
                .map(|ids| ids.iter().copied().map(MessageId::new).collect()),
            ..Default::default()
        }
    }

    pub(in crate::services::discord) fn stopped_turn(&self) -> bool {
        self.turn_removed && !self.stop_unconfirmed
    }

    pub(in crate::services::discord) fn discarded_count(&self) -> Option<usize> {
        self.discarded.as_ref().map(BTreeSet::len)
    }

    pub(in crate::services::discord) fn confirmed(&self) -> bool {
        self.native_completion != Some(false)
            && self.failed.is_empty()
            && self.discarded.is_some()
            && !self.transition_busy
            && !self.stop_unconfirmed
            && !self.end_unconfirmed
            && !matches!(
                self.execution,
                Some(ExecutionCleanup::Held(_) | ExecutionCleanup::Pending(_))
            )
    }

    /// One line naming every cause, or none when the clear left nothing behind.
    pub(in crate::services::discord) fn warning(&self) -> Option<String> {
        let kept = self
            .failed
            .contains(&"queue_read_only")
            .then_some(QUEUE_READ_ONLY);
        let other_failed = self.failed.iter().any(|what| *what != "queue_read_only");
        let saved = match (!other_failed, self.retried.is_empty()) {
            (false, _) if self.execution.is_some() => Some(HERDR_CLEANUP_UNCONFIRMED),
            (false, _) => Some(RETRY_FAILED),
            (true, false) => Some(RETRY_LANDED),
            (true, true) => None,
        };
        let busy_message = match &self.execution {
            Some(ExecutionCleanup::Held(_) | ExecutionCleanup::Pending(_)) => HERDR_TRANSITION_BUSY,
            _ => TRANSITION_BUSY,
        };
        let busy = self.transition_busy.then_some(busy_message);
        let stop = self.stop_unconfirmed.then_some(STOP_UNCONFIRMED);
        let end = self.end_unconfirmed.then_some(END_UNCONFIRMED);
        let previous = self
            .previous_session_unconfirmed
            .then_some("직전 세션 식별값을 확인하지 못했어요.");
        let causes: Vec<&str> = [kept, saved, busy, stop, end, previous]
            .into_iter()
            .flatten()
            .collect();
        (!causes.is_empty()).then(|| format!("⚠️ {}", causes.join(" ")))
    }

    pub(super) fn note_previous_session_error(&mut self, error: &str) {
        tracing::warn!(%error, "clear could not capture the previous provider session");
        self.previous_session_unconfirmed = true;
    }

    /// The cleared notice, the discarded count, and the warning line under them.
    pub(in crate::services::discord) fn reply(&self) -> String {
        if self.failed.contains(&"queue_read_only") {
            return self.warning().unwrap_or_default();
        }
        let count = match &self.discarded {
            Some(ids) => format!("대기 메시지 {}건을 비웠어요.", ids.len()),
            None => COUNT_UNKNOWN.to_string(),
        };
        if self.native_completion == Some(false) {
            return format!("{count}\n세션 정리를 아직 확인하지 못했어요.");
        }
        let execution = match &self.execution {
            Some(ExecutionCleanup::Held(reason)) => {
                format!("이전 Herdr 실행은 정리하지 못했어요. {reason}")
            }
            Some(ExecutionCleanup::Pending(reason)) => {
                format!("이전 Herdr 실행은 퇴역했지만 정리가 남아 있어요. {reason}")
            }
            Some(ExecutionCleanup::Retired)
                if !self.failed.is_empty() || self.discarded.is_none() =>
            {
                "이전 Herdr 실행을 정리했어요.".into()
            }
            _ => SESSION_CLEARED_RESPONSE.into(),
        };
        let complete = self.execution == Some(ExecutionCleanup::Retired)
            && self.failed.is_empty()
            && self.discarded.is_some();
        let mut lines = if self.execution.is_some() && !complete {
            vec![count, execution]
        } else {
            vec![execution, count]
        };
        if self.conversation_reset
            && matches!(
                self.execution,
                Some(ExecutionCleanup::Held(_) | ExecutionCleanup::Pending(_))
            )
        {
            lines.insert(0, "대화는 초기화했어요.".into());
        }
        if let Some(warning) = self.warning() {
            lines.push(warning);
        }
        lines.join("\n")
    }

    /// Takes the mailbox clear's write outcome and the queued and marker ids it discarded, each
    /// source id once, without the active or starting turn's.
    pub(super) fn absorb(&mut self, cleared: &ClearChannelResult) {
        self.turn_removed = cleared.removed_token.is_some();
        self.retried.extend_from_slice(&cleared.persistence.retried);
        self.failed.extend_from_slice(&cleared.persistence.failed);
        self.discarded = (!cleared.persistence.count_unknown).then(|| {
            let not_waiting = &cleared.persistence.not_waiting;
            cleared
                .discarded_message_ids
                .iter()
                .filter(|id| !not_waiting.contains(id))
                .copied()
                .collect()
        });
    }

    /// Only exact, durably removed mailbox sources settle consent custody.
    #[cfg(unix)]
    pub(super) async fn settle_consents(
        &mut self,
        shared: &std::sync::Arc<super::SharedData>,
        provider: &crate::services::provider::ProviderKind,
        channel: poise::serenity_prelude::ChannelId,
        cleared: &ClearChannelResult,
    ) {
        use crate::services::discord::router::herdr_consent;
        use crate::services::turn_orchestrator as queue;
        if herdr_consent::endpoint(channel.get()).is_none() || !self.failed.is_empty() {
            return;
        }
        let Some(discarded) = &self.discarded else {
            return;
        };
        let exact: BTreeSet<_> = cleared
            .queue_exit_events
            .iter()
            .flat_map(|event| event.intervention.source_message_queued_generations())
            .filter(|source| discarded.contains(&source.message_id))
            .map(|source| (source.message_id.get(), source.queued_generation))
            .collect();
        if exact.is_empty() {
            return;
        }
        let result = async {
            let snapshot = shared
                .mailbox(channel)
                .try_snapshot()
                .await
                .map_err(|error| format!("mailbox clear settlement: {error:?}"))?;
            let (disk, _) =
                queue::load_channel_pending_queue_checked(provider, &shared.token_hash, channel)?;
            let marker = queue::load_channel_pending_dispatch_marker_checked(
                provider,
                &shared.token_hash,
                channel,
            )?;
            let mut present: BTreeSet<_> = snapshot
                .intervention_queue
                .iter()
                .chain(disk.iter())
                .chain(marker.iter().map(|(item, _)| item))
                .flat_map(|item| {
                    item.source_message_ids
                        .iter()
                        .copied()
                        .chain([item.message_id])
                })
                .collect();
            present.extend(snapshot.active_user_message_id);
            present.extend(snapshot.active_absorbed_source_ids);
            present.extend(snapshot.pending_user_dispatch);
            present.extend(snapshot.pending_user_dispatch_source_ids);
            let store = herdr_consent::store();
            for (mut consent, intents) in store.unresolved()? {
                for intent in intents {
                    if intent.store == "mailbox"
                        && intent.provider == provider.as_str()
                        && intent.channel == channel.get()
                        && intent.id == format!("{}:{}", intent.source_message, intent.fifo)
                        && exact.contains(&(intent.source_message, intent.fifo))
                        && !present.contains(&MessageId::new(intent.source_message))
                    {
                        consent = store.acknowledge_discard(&consent, &intent)?;
                    }
                }
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(error) = result {
            self.fail("consent_discard", &error);
        }
    }

    /// The command message that asked for this clear was never waiting input.
    pub(in crate::services::discord) fn excluding(mut self, command: MessageId) -> Self {
        if let Some(ids) = self.discarded.as_mut() {
            ids.remove(&command);
        }
        self
    }

    /// A write the clear skipped or could not land; logged under `what`.
    pub(super) fn fail(&mut self, what: &'static str, error: &str) {
        tracing::error!(what, %error, "clear write not landed; a restart may restore discarded state");
        self.failed.push(what);
    }

    /// Runs `write`, and once more if it fails; the outcome is recorded under `what`.
    pub(super) async fn attempt<T, F, Fut>(&mut self, what: &'static str, mut write: F) -> Option<T>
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
#[path = "clear_count_tests.rs"]
mod clear_count_tests;

#[cfg(test)]
#[path = "herdr_report_tests.rs"]
mod herdr_report_tests;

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

#[cfg(all(test, unix))]
#[path = "consent_clear_tests.rs"]
mod consent_clear_tests;

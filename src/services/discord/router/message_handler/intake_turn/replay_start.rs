use super::*;
use crate::services::discord::queue_dispatch::busy_followup_retry::defer_unstarted_turn;
#[cfg(unix)]
use crate::services::discord::queue_dispatch::{AutomaticQueueProgression, automatic_progression};
use crate::services::discord::queue_io::QueueReleaseWatch;
#[cfg(unix)]
use crate::services::discord::queue_io::{
    kick_after_transition, schedule_deferred_idle_queue_kickoff_immediate,
};
use crate::services::discord::router::intake_dispatch::replay_admission::{
    self as admission, StartStop,
};
#[cfg(unix)]
use crate::services::tui_o::writer::agy_delivery::SettledInput;

pub(in crate::services::discord::router::message_handler) enum OwnedEnd {
    HandOff,
    NextTurn,
    Cancelled,
    SetupFailed(String),
    Deferred(&'static str),
}

pub(in crate::services::discord::router::message_handler) trait OwnedInput:
    Send + 'static
{
    fn settle(self, end: OwnedEnd) -> impl std::future::Future<Output = ()> + Send;
}

type Checked = Result<(), Result<IntakeExecution, Error>>;

pub(super) fn check<'a, O: OwnedInput>(
    shared: &'a Arc<SharedData>,
    provider: &'a ProviderKind,
    turn: &'a ExecutionContext,
    cancel_token: &'a Arc<CancelToken>,
    owner: &'a mut Option<O>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Checked> + Send + 'a>> {
    Box::pin(async move {
        let Some(pool) = shared
            .pg_pool
            .as_ref()
            .filter(|_| *provider == ProviderKind::Antigravity)
        else {
            return Ok(());
        };
        let input = admission::discord_input(
            provider.as_str(),
            turn.channel_id,
            turn.user_msg_id,
            turn.source_message_ids.iter().copied(),
            &turn.user_text,
        );
        let release = QueueReleaseWatch::observe(shared, provider, ChannelId::new(turn.channel_id));
        match admission::legacy_start(pool, &input).await {
            Ok(()) => Ok(()),
            Err(refused) => {
                let owned = owner.take();
                let consumed = matches!(refused, StartStop::Consumed);
                let requeue = owned.is_none() && turn.intake_outbox_id.is_none();
                let stopped = stop(
                    shared,
                    provider,
                    turn,
                    cancel_token,
                    (refused, requeue),
                    release,
                )
                .await;
                if let Some(owner) = owned {
                    let end = if consumed {
                        OwnedEnd::HandOff
                    } else {
                        OwnedEnd::Deferred("replay_start_deferred")
                    };
                    owner.settle(end).await;
                }
                Err(stopped)
            }
        }
    })
}

/// Settles a start that did not happen: a consumed request releases its claim, a deferred one
/// goes back to the front of its queue; `Err` when that custody was refused.
async fn stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    turn: &ExecutionContext,
    cancel_token: &Arc<CancelToken>,
    (stop, requeue_allowed): (StartStop, bool),
    release: QueueReleaseWatch,
) -> Result<IntakeExecution, Error> {
    let (requeue, reason) = match &stop {
        StartStop::Consumed => (false, "replay_start_consumed"),
        StartStop::Deferred(why) => {
            tracing::warn!(
                channel_id = turn.channel_id,
                why,
                "intake start deferred by its replay check"
            );
            (true, "replay_start_deferred")
        }
    };
    let outcome = if requeue {
        IntakeExecution::Deferred
    } else {
        IntakeExecution::ConsumedProtected
    };
    let requeue_here = requeue && requeue_allowed;
    let requeued =
        defer_unstarted_turn(shared, provider, turn, cancel_token, requeue_here, reason).await;
    if requeued {
        release.arm(reason);
    }
    if requeued || !requeue_here {
        return Ok(outcome);
    }
    Err(format!(
        "replay start deferred; channel {} refused the requeue",
        turn.channel_id
    )
    .into())
}

#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
pub(in crate::services::discord::router::message_handler) enum SetupError {
    #[error("agy previous output still has custody")]
    PreviousTurnOpen,
    #[error("agy input already settled: {0:?}")]
    AlreadySettled(SettledInput),
    #[error("timer_woken")]
    TimerWoken,
    #[error("{0}")]
    Failed(String),
}

#[cfg(unix)]
impl<T: Into<String>> From<T> for SetupError {
    fn from(error: T) -> Self {
        Self::Failed(error.into())
    }
}

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) const TRANSITION_BUSY: &str =
    "agy recorded channel transition busy";

#[cfg(unix)]
impl From<SetupError> for HeadlessTurnStartError {
    fn from(error: SetupError) -> Self {
        let reason = error.to_string();
        match error {
            SetupError::Failed(_)
                if !matches!(
                    reason.as_str(),
                    "pending_rpc"
                        | "activity_not_quiet"
                        | "agy recorded execution is still unsettled"
                        | "agy recorded channel transition busy"
                ) =>
            {
                Self::SetupFailed(reason)
            }
            _ => Self::Conflict(reason),
        }
    }
}

#[cfg(unix)]
fn setup_failure_reason(error: &str) -> &'static str {
    match error {
        "agy delivery journal unavailable" => "전달 기록 판독 실패",
        "session_mismatch" => "세션 불일치(상주 릴레이 전환 대기)",
        "pending_rpc" | "activity_not_quiet" => "직전 작업 정리 중",
        "relay_ended" | "socket_unavailable" => "릴레이 프로세스 종료 또는 미응답",
        "cli_launch_failed" => "CLI 실행 실패/미발견",
        "setup_incomplete" => "세션 초기화 미완료",
        "agy recorded turn awaits custody recovery" => "세션 준비 시간 초과",
        "agy recorded execution is still unsettled" => "앞 실행 기록이 정리되지 않음",
        TRANSITION_BUSY => "채널 세션 전환 진행 중",
        "agy recorded writer is not ready" => "세션 출력 준비 안 됨",
        _ if crate::services::agy_acp::login_required(error) => {
            "로그인 필요(이 컴퓨터에서 agy에 직접 로그인해 주세요)"
        }
        _ => "실행 준비 중 내부 오류",
    }
}

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) async fn defer_unsettled_setup(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    state: &ExecutionContext,
    cancel: &Arc<CancelToken>,
    elapsed: std::time::Duration,
    error: SetupError,
) -> Result<IntakeExecution, Error> {
    use crate::services::discord::gateway::send_outbound_message_with_nonce_classified;
    use crate::services::discord::placeholder_controller::edit_message_with_retry;
    let notify = |destination, existing, text: String| async move {
        let (http, shared) = (http.clone(), shared.clone());
        if let Some(message) = existing {
            edit_message_with_retry(http, shared, destination, message, &text)
                .await
                .map(|()| message)
        } else {
            let nonce = format!("agy-{}", state.busy_followup_retry_user_msg_id);
            send_outbound_message_with_nonce_classified(http, shared, destination, &text, &nonce)
                .await
                .map_err(|_| "agy preservation notice failed".to_string())
        }
    };
    let timer = matches!(error, SetupError::TimerWoken);
    let result = hand_back_setup(shared, state, cancel, elapsed, error, notify).await;
    if timer && result.is_ok() {
        crate::services::discord::outbound::o_writer_io::agy::recovery::wake_timer(
            http,
            shared,
            state.channel_id,
        );
    }
    result
}

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) async fn settle_owner_setup<
    O: OwnedInput,
>(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    state: &ExecutionContext,
    cancel: &Arc<CancelToken>,
    owner: O,
    error: SetupError,
) {
    use crate::services::provider::CancelSource;
    let channel = ChannelId::new(state.channel_id);
    let hold = "agy_setup_unsettled";
    let stopped = cancel.cancel_source_kind() == Some(CancelSource::ExplicitStop);
    tracing::warn!(channel_id = channel.get(), %error, "agy setup unsettled; the owner keeps its input");
    let release = QueueReleaseWatch::observe(shared, &shared.provider, channel);
    crate::services::discord::mailbox_finish::release_unstarted_turn(shared, channel, cancel).await;
    match error {
        SetupError::AlreadySettled(SettledInput::Reported) => {
            return owner.settle(OwnedEnd::HandOff).await;
        }
        SetupError::AlreadySettled(SettledInput::Cleared) => {
            owner.settle(OwnedEnd::Cancelled).await;
            let send = crate::services::discord::http::send_channel_message;
            if let Err(error) = send(http, channel, CLEARED_INPUT).await {
                tracing::warn!(channel_id = channel.get(), %error, "cleared input notice failed");
            }
            return;
        }
        _ if stopped => return owner.settle(OwnedEnd::Cancelled).await,
        SetupError::PreviousTurnOpen => owner.settle(OwnedEnd::NextTurn).await,
        SetupError::TimerWoken => {
            owner.settle(OwnedEnd::NextTurn).await;
            crate::services::discord::outbound::o_writer_io::agy::recovery::wake_timer(
                http,
                shared,
                channel.get(),
            );
        }
        SetupError::Failed(why) if why == TRANSITION_BUSY => {
            owner.settle(OwnedEnd::NextTurn).await;
            kick_after_transition(shared, &shared.provider, channel, channel, hold);
            return;
        }
        SetupError::Failed(why) => owner.settle(OwnedEnd::SetupFailed(why)).await,
    }
    release.arm(hold);
}

#[cfg(unix)]
const CLEARED_INPUT: &str =
    "⚠ 이 입력은 이전 실행이 결과 없이 정리돼 다시 실행하지 않았습니다. 필요하면 다시 보내 주세요.";

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) async fn hand_back_setup<
    F: std::future::Future<Output = Result<MessageId, String>>,
>(
    shared: &Arc<SharedData>,
    state: &ExecutionContext,
    cancel: &Arc<CancelToken>,
    elapsed: std::time::Duration,
    error: SetupError,
    notify: impl FnOnce(ChannelId, Option<MessageId>, String) -> F,
) -> Result<IntakeExecution, Error> {
    use crate::services::discord::busy_followup_retry_store as retry;
    let provider = ProviderKind::Antigravity;
    let channel = state.channel_id;
    let id = state.busy_followup_retry_user_msg_id;
    let consumed = match state.intake_outbox_id {
        Some(_) => IntakeExecution::Executed,
        None => IntakeExecution::ConsumedProtected,
    };
    let (decision, reason) = match &error {
        SetupError::AlreadySettled(settled) => {
            tracing::warn!(channel, id = state.user_msg_id, %error, "agy input is not run again");
            crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                shared,
                ChannelId::new(channel),
                cancel,
            )
            .await;
            if *settled == SettledInput::Cleared {
                notify(ChannelId::new(channel), None, CLEARED_INPUT.into()).await?;
            }
            return Ok(consumed);
        }
        SetupError::PreviousTurnOpen => (None, "앞 턴이 아직 끝나지 않음"),
        SetupError::TimerWoken => (None, "타이머 출력 게시 대기"),
        SetupError::Failed(detail) => (
            Some(retry::record_attempt(
                &provider,
                (channel, id, 0),
                &state.source_message_ids,
                elapsed,
            )),
            setup_failure_reason(detail),
        ),
    };
    tracing::warn!(channel, %error, reason, charged = decision.is_some(), "agy setup unsettled; input returns to mailbox retry");
    let held = ChannelId::new(channel);
    let hold = "agy_setup_unsettled";
    let release = QueueReleaseWatch::observe(shared, &provider, held);
    if !defer_unstarted_turn(shared, &provider, state, cancel, true, hold).await {
        return Err(format!("agy setup handback; channel {channel} refused the requeue").into());
    }
    let snapshot = crate::services::discord::mailbox_snapshot(shared, held).await;
    match automatic_progression(shared, &provider, held, &snapshot) {
        AutomaticQueueProgression::Eligible(next) if next.get() != state.user_msg_id => {
            schedule_deferred_idle_queue_kickoff_immediate(
                shared.clone(),
                provider.clone(),
                held,
                hold,
            );
        }
        AutomaticQueueProgression::BlockedByCappedRetries => {}
        _ if matches!(&error, SetupError::Failed(why) if why == TRANSITION_BUSY) => {
            kick_after_transition(shared, &provider, held, held, hold);
        }
        _ => release.arm(hold),
    }
    let outcome = match state.intake_outbox_id {
        Some(_) => IntakeExecution::Executed,
        None => IntakeExecution::Deferred,
    };
    match decision {
        Some(Err(error)) => tracing::warn!(channel,%error,"agy retry budget unavailable"),
        Some(Ok(decision)) if decision.capped => {
            let text = format!(
                "⚠ Antigravity 세션 정착 대기 재시도 한도({}회)에 도달해 자동 재시도를 중단했습니다. 사유: {reason}. 이 입력은 큐에 보존되지만 자동으로 실행되지 않으니 다시 보내 주세요.",
                retry::MAX_BUSY_RETRY_COUNT
            );
            let existing = decision
                .state
                .notice_bound
                .then(|| MessageId::new(decision.state.notice_message_id));
            let notice = notify(ChannelId::new(channel), existing, text).await?;
            retry::bind_notice_if_absent(&provider, channel, id, notice.get())?;
        }
        _ => {}
    }
    Ok(outcome)
}

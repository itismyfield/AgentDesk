use super::*;
use crate::services::discord::queue_io::QueueReleaseWatch;
#[cfg(unix)]
use crate::services::discord::queue_io::kick_after_transition;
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
            .filter(|_| *provider == ProviderKind::Antigravity && turn.intake_outbox_id.is_none())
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
        match admission::legacy_start(pool, &input).await {
            Ok(()) => Ok(()),
            Err(refused) => {
                let owned = owner.take();
                let consumed = matches!(refused, StartStop::Consumed);
                crate::services::discord::mailbox_finish::release_unstarted_turn(
                    shared,
                    ChannelId::new(turn.channel_id),
                    cancel_token,
                )
                .await;
                let stopped = match refused {
                    StartStop::Consumed => IntakeExecution::ConsumedProtected,
                    StartStop::Deferred(why) => {
                        tracing::warn!(
                            channel_id = turn.channel_id,
                            why,
                            "intake start deferred by its replay check"
                        );
                        IntakeExecution::Deferred
                    }
                };
                if let Some(owner) = owned {
                    let end = if consumed {
                        OwnedEnd::HandOff
                    } else {
                        OwnedEnd::Deferred("replay_start_deferred")
                    };
                    owner.settle(end).await;
                }
                Err(Ok(stopped))
            }
        }
    })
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
pub(in crate::services::discord::router::message_handler) async fn stop_unowned_setup(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    state: &ExecutionContext,
    cancel: &Arc<CancelToken>,
    error: SetupError,
) -> Result<IntakeExecution, Error> {
    let channel = ChannelId::new(state.channel_id);
    crate::services::discord::mailbox_finish::unwind_unstarted_turn(shared, channel, cancel).await;
    match error {
        SetupError::AlreadySettled(SettledInput::Reported) => {
            Ok(IntakeExecution::ConsumedProtected)
        }
        SetupError::AlreadySettled(SettledInput::Cleared) => {
            crate::services::discord::http::send_channel_message(http, channel, CLEARED_INPUT)
                .await?;
            Ok(IntakeExecution::ConsumedProtected)
        }
        SetupError::TimerWoken => {
            crate::services::discord::outbound::o_writer_io::agy::recovery::wake_timer(
                http,
                shared,
                channel.get(),
            );
            Err(error.to_string().into())
        }
        _ => Err(error.to_string().into()),
    }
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

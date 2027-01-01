use super::*;
use crate::services::chat::agy_delivery::SettledInput;
use crate::services::chat::input::dispatch::replay_admission::{self as admission, StartStop};
use crate::services::chat::queue::QueueReleaseWatch;
use crate::services::chat::queue::kick_after_transition;
use crate::services::chat::queue::retained_notice;
use crate::services::chat::shared_state::ReplayIo;
use crate::services::cluster::intake_turn::IntakeExecution;
use crate::services::turn_orchestrator::HeadlessTurnStartError;
use tokio::time::{Duration, Instant};

pub enum OwnedEnd {
    HandOff,
    NextTurn,
    Cancelled,
    Deferred(&'static str),
}

type Checked = Result<(), Result<IntakeExecution, Error>>;

pub(in crate::services::chat::input::start) async fn pending_setup(
    owner: Option<OwnerTurn>,
    cancel: &CancelToken,
) -> Option<OwnerTurn> {
    let owner = owner?;
    if cancel.user_stopped() {
        owner.settle(OwnedEnd::Cancelled).await;
        return None;
    }
    Some(owner)
}

pub fn check<'a>(
    shared: &'a Arc<SharedData>,
    provider: &'a ProviderKind,
    turn: &'a ExecutionContext,
    cancel_token: &'a Arc<CancelToken>,
    owner: &'a mut Option<OwnerTurn>,
    input: &'a mut super::race_loss::ChannelInput,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Checked> + Send + 'a>> {
    Box::pin(async move {
        let Some(pool) = shared
            .pg_pool
            .as_ref()
            .filter(|_| *provider == ProviderKind::Antigravity && turn.intake_outbox_id.is_none())
        else {
            return Ok(());
        };
        let canonical = admission::discord_input(
            provider.as_str(),
            turn.channel_id,
            turn.user_msg_id,
            turn.source_message_ids.iter().copied(),
            &turn.user_text,
        );
        match admission::legacy_start(pool, &canonical).await {
            Ok(()) => Ok(()),
            Err(refused) => {
                let owned = owner.take();
                let consumed = matches!(refused, StartStop::Consumed);
                if !consumed {
                    input.deferred(cancel_token, None).await;
                }
                crate::services::chat::mailbox_finish::release_unstarted_turn(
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
                if consumed {
                    if let Some(owner) = owned {
                        owner.settle(OwnedEnd::HandOff).await;
                    }
                } else if let Some(owner) = pending_setup(owned, cancel_token).await {
                    owner
                        .settle(OwnedEnd::Deferred("replay_start_deferred"))
                        .await;
                }
                Err(Ok(stopped))
            }
        }
    })
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("resident relay needs host reconnect")]
    Reconnect,
    #[error("agy previous output still has custody")]
    PreviousTurnOpen,
    #[error("agy input already settled: {0:?}")]
    AlreadySettled(SettledInput),
    #[error("timer_woken")]
    TimerWoken,
    #[error("{0}")]
    Failed(String),
}

impl<T: Into<String>> From<T> for SetupError {
    fn from(error: T) -> Self {
        Self::Failed(error.into())
    }
}

pub const TRANSITION_BUSY: &str = "agy recorded channel transition busy";

fn setup_failure(reason: &str) -> bool {
    !matches!(
        reason,
        "pending_rpc"
            | "activity_not_quiet"
            | "agy recorded execution is still unsettled"
            | TRANSITION_BUSY
    )
}

impl From<SetupError> for HeadlessTurnStartError {
    fn from(error: SetupError) -> Self {
        let reason = error.to_string();
        match error {
            SetupError::Failed(_) if setup_failure(&reason) => Self::SetupFailed(reason),
            _ => Self::Conflict(reason),
        }
    }
}

pub async fn stop_unowned_setup(
    replay: &ReplayIo,
    shared: &Arc<SharedData>,
    state: &ExecutionContext,
    cancel: &Arc<CancelToken>,
    error: SetupError,
) -> Result<IntakeExecution, Error> {
    let channel = ChannelId::new(state.channel_id);
    crate::services::chat::mailbox_finish::unwind_unstarted_turn(shared, channel, cancel).await;
    match error {
        SetupError::AlreadySettled(SettledInput::Reported) => {
            Ok(IntakeExecution::ConsumedProtected)
        }
        SetupError::AlreadySettled(SettledInput::Cleared) => {
            (replay.send)(channel, CLEARED_INPUT).await?;
            Ok(IntakeExecution::ConsumedProtected)
        }
        SetupError::TimerWoken => {
            (replay.wake)(shared, channel.get());
            Err(error.to_string().into())
        }
        _ => Err(error.to_string().into()),
    }
}

pub async fn settle_owner_setup(
    replay: &ReplayIo,
    shared: &Arc<SharedData>,
    state: &ExecutionContext,
    cancel: &Arc<CancelToken>,
    owner: OwnerTurn,
    error: SetupError,
) {
    use crate::services::project_engine::agent;
    let channel = ChannelId::new(state.channel_id);
    let hold = "agy_setup_unsettled";
    let release = QueueReleaseWatch::observe(shared, &shared.provider, channel);
    crate::services::chat::mailbox_finish::release_unstarted_turn(shared, channel, cancel).await;
    let owner = if matches!(error, SetupError::AlreadySettled(_)) {
        owner
    } else if let Some(owner) = pending_setup(Some(owner), cancel).await {
        owner
    } else {
        return;
    };
    if let SetupError::Failed(why) = &error
        && setup_failure(why)
        && owner.claim().followers().is_empty()
        && let Some(input) = agent::project_input(&state.input_origin_ids)
        && let Some(pool) = shared.pg_pool.as_ref()
    {
        match agent::setup_failed(pool, input, shared.provider.as_str(), channel.get(), why).await {
            Ok(true) => return owner.fail_locally().await,
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, "project start failure not saved"),
        }
    }
    tracing::warn!(channel_id = channel.get(), %error, "agy setup unsettled");
    match error {
        SetupError::AlreadySettled(SettledInput::Reported) => {
            return owner.settle(OwnedEnd::HandOff).await;
        }
        SetupError::AlreadySettled(SettledInput::Cleared) => {
            owner.settle(OwnedEnd::Cancelled).await;
            if let Err(error) = (replay.send)(channel, CLEARED_INPUT).await {
                tracing::warn!(channel_id = channel.get(), %error, "cleared input notice failed");
            }
            return;
        }
        SetupError::Reconnect => {
            owner
                .hold_before_submit("first input held: Reconnect")
                .await
        }
        SetupError::PreviousTurnOpen => owner.settle(OwnedEnd::NextTurn).await,
        SetupError::TimerWoken => {
            owner.settle(OwnedEnd::NextTurn).await;
            (replay.wake)(shared, channel.get());
        }
        SetupError::Failed(why) if why == TRANSITION_BUSY => {
            owner.settle(OwnedEnd::NextTurn).await;
            kick_after_transition(shared, &shared.provider, channel, channel, hold);
            return;
        }
        SetupError::Failed(why) if crate::services::agy_acp::login_required(&why) => {
            owner.settle(OwnedEnd::NextTurn).await
        }
        SetupError::Failed(why) => {
            if let Some((namespace, held)) = owner.setup_failed(why).await
                && let Some(pool) = shared.pg_pool.as_ref()
                && let Err(error) = retained_notice::enqueue(
                    pool,
                    shared.provider.as_str(),
                    channel.get(),
                    &namespace,
                    &held,
                    Some((shared, Instant::now() + Duration::from_secs(2))),
                )
                .await
            {
                tracing::warn!(channel_id = channel.get(), %error, "setup hold notice failed");
            }
            return release.arm_settings(hold);
        }
    }
    release.arm(hold);
}

const CLEARED_INPUT: &str = "이미 시작한 일이 두 번 실행될 수 있어 자동으로 다시 보내지 않아요. 작업 결과를 먼저 확인해 주세요.";

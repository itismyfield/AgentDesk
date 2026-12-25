use crate::db::dispatched_sessions::termination::KillExecution;
use std::sync::Arc;

use serenity::ChannelId;

use super::{HardStopRuntimeResult, HealthRegistry, RuntimeTurnStopResult, shared_for_provider};
use crate::services::discord::MailboxLookup::{Create, Peek};
use crate::services::discord::turn_stop::{ChannelJudgement, ChannelStop, keeps_turn};
use crate::services::discord::{self as discord, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{FinishTurnResult, TokenFinish, fenced_execution};
use poise::serenity_prelude as serenity;

#[cfg(test)]
pub(super) mod judged_finish_tests;
mod turn_stop_port;

pub struct ProviderChannelStop(Option<JudgedChannel>);

struct JudgedChannel {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    stop: ChannelJudgement,
}

impl ProviderChannelStop {
    pub(crate) fn host_refused(&self) -> bool {
        match &self.0 {
            Some(judged) => keeps_turn(&judged.stop),
            None => fenced_execution().is_some(),
        }
    }

    pub(crate) fn idle(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|judged| matches!(judged.stop, Ok(None)))
    }

    pub(crate) fn unobserved_reason(&self) -> Option<&'static str> {
        self.0
            .as_ref()?
            .stop
            .as_ref()
            .err()
            .map(|error| error.reason())
    }

    pub(crate) fn session(&self) -> Option<String> {
        self.judged_stop()?.session().map(str::to_string)
    }

    fn judged_stop(&self) -> Option<&ChannelStop> {
        self.0.as_ref()?.stop.as_ref().ok()?.as_ref()
    }
}

pub(crate) async fn judge_provider_channel_stop(
    registry: &HealthRegistry,
    provider_name: &str,
    channel: ChannelId,
) -> ProviderChannelStop {
    let judged = async {
        let provider = ProviderKind::from_str(provider_name)?;
        let shared = shared_for_provider(registry, &provider, channel).await?;
        let stop = ChannelStop::offline_if_closed(
            ChannelStop::judge(&shared, &provider, channel, None).await,
        );
        Some(JudgedChannel {
            shared,
            provider,
            channel,
            stop,
        })
    };
    ProviderChannelStop(judged.await)
}

pub(crate) async fn stop_judged_provider_channel(
    judged: ProviderChannelStop,
    reason: &str,
    cleanup_policy: crate::domain::tmux_cleanup::TmuxCleanupPolicy,
) -> Option<RuntimeTurnStopResult> {
    let JudgedChannel {
        shared,
        provider,
        channel,
        stop,
    } = judged.0?;
    let stop = super::stop_judged_channel_runtime(
        &shared,
        &provider,
        channel,
        stop,
        reason,
        cleanup_policy,
    );
    Some(stop.await)
}

pub(crate) async fn stop_channel_runtime(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &str,
    cleanup_policy: crate::domain::tmux_cleanup::TmuxCleanupPolicy,
    (approved, execution): (Option<Option<&str>>, Option<&KillExecution>),
) -> RuntimeTurnStopResult {
    let stop = ChannelStop::judge(shared, provider, channel_id, approved).await;
    if let Some(execution) = execution {
        let actor = stop.as_ref().ok().and_then(|stop| stop.as_ref());
        let same = actor.is_some_and(|actor| {
            execution.active()
                && actor.token().turn_nonce() == execution.nonce.as_deref()
                && approved.flatten().is_none()
                && !actor.refused()
        });
        if !same {
            return host_guard_preserved(shared, channel_id).await;
        }
    }
    super::stop_judged_channel_runtime(shared, provider, channel_id, stop, reason, cleanup_policy)
        .await
}

pub(super) async fn host_guard_preserved(
    shared: &SharedData,
    channel: ChannelId,
) -> RuntimeTurnStopResult {
    preserved(
        shared,
        channel,
        RuntimeTurnStopResult::preserved_by_host_guard,
    )
    .await
}

pub(super) async fn preserved(
    shared: &SharedData,
    channel: ChannelId,
    kept: impl FnOnce(usize) -> RuntimeTurnStopResult,
) -> RuntimeTurnStopResult {
    let snapshot = discord::mailbox_snapshot(shared, channel).await;
    kept(snapshot.queue_depth())
}

pub(super) async fn finish_judged_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    (stop, judged_termination): (Option<&ChannelStop>, bool),
) -> Result<FinishTurnResult, RuntimeTurnStopResult> {
    let key = stop.map(ChannelStop::token);
    let finish = discord::mailbox_finish::mailbox_finish_stopped_turn;
    let finish = finish(shared, provider, channel, key, Create);
    match finish.await {
        TokenFinish::Finished(finish) | TokenFinish::NoActiveTurn(finish) => Ok(finish),
        TokenFinish::TokenMismatch { .. } => {
            let superseded =
                |depth| RuntimeTurnStopResult::token_superseded(depth, judged_termination);
            Err(preserved(shared, channel, superseded).await)
        }
        TokenFinish::Unavailable if key.is_none() => Ok(discord::unavailable_finish_turn_result()),
        TokenFinish::Unavailable | TokenFinish::NoMailbox => {
            Err(preserved(shared, channel, RuntimeTurnStopResult::finish_unobserved).await)
        }
    }
}

pub(super) async fn finish_found_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    judged: &ChannelJudgement,
) -> Result<FinishTurnResult, HardStopRuntimeResult> {
    #[cfg(test)]
    judged_finish_tests::after_judge(channel).await;
    let Ok(stop) = judged else {
        return Err(HardStopRuntimeResult::finish_unobserved());
    };
    let key = stop.as_ref().map(ChannelStop::token);
    match discord::mailbox_finish_judged_turn(shared, provider, channel, key, Peek).await {
        TokenFinish::Finished(finish) | TokenFinish::NoActiveTurn(finish) => Ok(finish),
        TokenFinish::NoMailbox => Ok(discord::unavailable_finish_turn_result()),
        TokenFinish::Unavailable if key.is_none() => Ok(discord::unavailable_finish_turn_result()),
        TokenFinish::TokenMismatch { has_pending } => {
            Err(HardStopRuntimeResult::token_superseded(has_pending))
        }
        TokenFinish::Unavailable => Err(HardStopRuntimeResult::finish_unobserved()),
    }
}

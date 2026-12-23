//! Slash stop execution keeps provider-owned settlement apart from legacy cleanup.
use super::super::{SharedData, turn_stop};
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;
use turn_stop::CommandStop;

pub(in crate::services::discord) struct StopReply {
    stop: CommandStop,
    cancelled_herdr: Option<Arc<CancelToken>>,
}

pub(super) fn command_text(stop: &CommandStop) -> &'static str {
    match stop {
        CommandStop::Observed(sent) => turn_stop::observed_stop_text(*sent),
        CommandStop::Stop(_) => super::STOPPING_RESPONSE,
        #[cfg(unix)]
        CommandStop::Herdr(stop) => stop.reply(),
        CommandStop::AlreadyStopping => super::ALREADY_STOPPING_RESPONSE,
        CommandStop::HostRefused => super::HOST_REFUSED_STOP_RESPONSE,
        CommandStop::ActiveTurnRefused => {
            "이 세션의 호스트를 확인하지 못해 중지하지 않았어요. 턴은 계속 진행돼요."
        }
        CommandStop::NoActiveTurn => super::NO_ACTIVE_TURN_RESPONSE,
    }
}

impl StopReply {
    pub(in crate::services::discord) fn text(&self) -> &'static str {
        command_text(&self.stop)
    }

    /// The typed result a holder answers a forwarded stop with.
    fn wire(&self) -> serde_json::Value {
        let outcome =
            |outcome: &str| serde_json::json!({"outcome": outcome, "effect_started": false});
        match &self.stop {
            CommandStop::Observed(sent) => {
                serde_json::json!({"outcome": if *sent {"native_pending"} else {"unconfirmed"}, "effect_started": sent})
            }
            CommandStop::Stop(_) => {
                serde_json::json!({"outcome": "stopping", "effect_started": true})
            }
            #[cfg(unix)]
            CommandStop::Herdr(stop) => {
                let seen = stop.observation();
                serde_json::json!({"outcome": "herdr", "intent": seen.intent,
                    "delivery": seen.delivery, "reason": seen.reason,
                    "settlement": seen.settlement, "effect_started": seen.delivery != "not_sent"})
            }
            CommandStop::AlreadyStopping => outcome("already_stopping"),
            CommandStop::HostRefused | CommandStop::ActiveTurnRefused => outcome("host_refused"),
            CommandStop::NoActiveTurn => outcome("no_active_turn"),
        }
    }

    /// Called after the Discord acknowledgement, just as for legacy slash stop.
    pub(in crate::services::discord) async fn finish(
        self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
    ) {
        let Self {
            stop,
            cancelled_herdr,
        } = self;
        #[cfg(not(unix))]
        let _ = cancelled_herdr;
        {
            match stop {
                CommandStop::Observed(_) => {}
                CommandStop::Stop(stop) => {
                    stop.stop(
                        crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession,
                        "/stop",
                    )
                    .await;
                    after_native_publish(shared, provider, channel, None).await;
                }
                #[cfg(unix)]
                CommandStop::Herdr(_) => {
                    if let Some(token) = cancelled_herdr {
                        super::super::zombie_foreground_release::release_cancelled_herdr_turn(
                            shared, provider, channel, &token,
                        )
                        .await;
                    }
                }
                CommandStop::AlreadyStopping
                | CommandStop::HostRefused
                | CommandStop::ActiveTurnRefused
                | CommandStop::NoActiveTurn => {}
            }
        }
    }
}

pub(in crate::services::discord) async fn run_slash_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> StopReply {
    let (stop, cancelled_herdr) =
        turn_stop::judged_stop::begin_slash_stop(shared, provider, channel).await;
    StopReply {
        stop,
        cancelled_herdr,
    }
}

/// A non-forced cancel's `/stop` on a live Herdr turn of this runtime, as the holder answers it;
/// `None` when no runtime serves the channel or its turn is not one, and nothing was done.
pub(crate) async fn run_herdr_cancel(
    registry: &crate::services::discord::health::HealthRegistry,
    provider: &ProviderKind,
    channel: u64,
) -> Option<serde_json::Value> {
    let channel = ChannelId::new(channel);
    let shared = registry
        .shared_for_provider_on_channel(provider, channel)
        .await?;
    let stop = turn_stop::ChannelStop::herdr_user_stop(&shared, provider, channel).await?;
    let reply = StopReply {
        stop,
        cancelled_herdr: None,
    };
    let wire = reply.wire();
    reply.finish(&shared, provider, channel).await;
    Some(wire)
}

/// Stops the holder turn named by a row the agent route selected.
#[cfg(unix)]
pub(crate) async fn run_herdr_agent_stop(
    registry: &crate::services::discord::health::HealthRegistry,
    expected: &crate::services::agents::turn::AgentHerdrStop,
) -> Option<serde_json::Value> {
    let owner = &expected.execution.owner;
    let provider = ProviderKind::from_str(&owner.provider)?;
    let channel = owner.channel_id.parse::<u64>().ok().filter(|id| *id != 0)?;
    let channel = ChannelId::new(channel);
    let shared = registry
        .shared_for_provider_on_channel(&provider, channel)
        .await?;
    let stop =
        turn_stop::ChannelStop::herdr_agent_stop(&shared, &provider, channel, expected).await?;
    Some(
        StopReply {
            stop,
            cancelled_herdr: None,
        }
        .wire(),
    )
}

/// What `/stop` answers once its owner took the cancel: a Herdr holder's answer as it is, and
/// "stopping" for a cancel that carries none.
pub(in crate::services::discord) fn remote_cancel_reply(answer: &serde_json::Value) -> String {
    match answer.get("outcome") {
        Some(_) => holder_reply(answer),
        None => super::STOPPING_RESPONSE.to_owned(),
    }
}

fn holder_reply(answer: &serde_json::Value) -> String {
    if answer["outcome"] == "unconfirmed" && answer["notice"] == false {
        return "같은 중단 요청의 결과를 이미 안내했어요.".into();
    }
    let field = |key: &str| {
        answer
            .get(key)
            .and_then(|value| value.as_str())
            .unwrap_or("")
    };
    let fixed = match (field("outcome"), field("delivery")) {
        ("herdr", "sent") => "holder 노드가 중지 키를 보냈어요. 작업 종료 기록을 기다려요.",
        ("herdr", "indeterminate") => {
            "holder 노드가 중지 키 전달을 확인하지 못했어요. 재전송하지 않고 종료 기록을 기다려요."
        }
        ("herdr", "not_sent") => {
            return format!(
                "holder 노드가 중지 키를 보내지 않았어요 ({}).",
                field("reason")
            );
        }
        ("herdr", _) => "holder 노드의 중지 키 전달 결과를 확인하지 못했어요. 다시 보내지 않아요.",
        ("unconfirmed", _) => turn_stop::observed_stop_text(false),
        ("native_pending", _) => turn_stop::observed_stop_text(true),
        ("completed", _) => "중단 대상 작업이 이미 끝났거나 바뀌었어요.",
        ("stopping", _) => super::STOPPING_RESPONSE,
        ("already_stopping", _) => super::ALREADY_STOPPING_RESPONSE,
        ("host_refused", _) => super::HOST_REFUSED_STOP_RESPONSE,
        ("no_active_turn", _) => super::NO_ACTIVE_TURN_RESPONSE,
        _ => return format!("holder 노드가 중지를 거절했어요 ({}).", field("reason")),
    };
    fixed.to_owned()
}

/// Preserve the existing recovery and queue consequences after a confirmed native publish.
pub(in crate::services::discord) async fn after_native_publish(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    text_source: Option<&'static str>,
) {
    if let Some(source) = text_source {
        complete_text_stop(shared, provider, channel, source, true);
        return;
    }
    let release = super::super::zombie_foreground_release::release_zombie_foreground_turn(
        shared, provider, channel, "/stop",
    )
    .await;
    if matches!(
        release.verdict,
        Some(
            super::super::zombie_foreground_release::ZombieForegroundVerdict::HoldLiveBridge
                | super::super::zombie_foreground_release::ZombieForegroundVerdict::HoldTuiNotIdle
        )
    ) {
        super::super::queue_io::arm_slow_idle_queue_backstop_if_queue_nonempty(
            shared,
            provider,
            channel,
            "slash_stop_held_release",
        )
        .await;
    }
    log_info_event!(
        "discord_cancel_signal_sent",
        channel_id = channel.get(),
        provider = provider.as_str(),
        status = if release.released { "released" } else { "sent" },
        mailbox_foreground_released = release.released,
        zombie_verdict = release.verdict_str(),
        queue_depth_after = release.queue_depth_after,
        queue_kickoff_scheduled = release.queue_kickoff_scheduled,
    );
}

pub(super) fn complete_text_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    source: &'static str,
    termination_recorded: bool,
) {
    crate::services::turn_cancel_finalizer::finalize_turn_cancel(
        crate::services::turn_cancel_finalizer::FinalizeTurnCancelRequest::from_text_stop(
            provider.clone(),
            channel,
            source,
            termination_recorded,
        ),
    );
    super::text_commands::schedule_text_stop_pending_queue_drain(shared, provider, channel, source);
}

#[cfg(test)]
mod tests {
    use super::*;
    use poise::serenity_prelude::{MessageId, UserId};
    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn a2b_committed_terminal_protects_only_its_exact_episode() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        for (same, live) in [(true, true), (true, false), (false, true)] {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let channel = ChannelId::new(7_212_330 + u64::from(same) + 2 * u64::from(live));
            let committed = Arc::new(CancelToken::new());
            let _bridge = live.then(|| committed.native_stop.register_bridge());
            committed.native_stop.completed();
            let active = if same {
                committed.clone()
            } else {
                Arc::new(CancelToken::new())
            };
            assert!(
                shared
                    .mailbox(channel)
                    .try_start_turn(
                        active.clone(),
                        UserId::new(42),
                        MessageId::new(channel.get() + 1),
                    )
                    .await
            );

            let stop =
                turn_stop::begin_user_stop(&shared, &ProviderKind::Claude, channel, false, "!stop")
                    .await;
            if same && live {
                assert!(matches!(stop, CommandStop::NoActiveTurn));
                assert!(!active.cancelled.load(Ordering::Acquire));
                let owner = shared
                    .mailbox_peek(channel)
                    .unwrap()
                    .cancel_token()
                    .await
                    .unwrap();
                assert!(
                    owner
                        .as_ref()
                        .is_some_and(|owner| Arc::ptr_eq(owner, &active))
                );
            } else {
                assert!(matches!(stop, CommandStop::Stop(_)));
                assert!(active.cancelled.load(Ordering::Acquire));
            }
        }
    }
}

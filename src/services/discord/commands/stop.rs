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
                serde_json::json!({"outcome": if *sent {"native_pending"} else {"unconfirmed"},
                    "intent": if *sent {"recorded"} else {"refused"}, "effect_started": sent})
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
                    after_native_publish(shared, provider, channel, "/stop", stop.token()).await;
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
async fn after_native_publish(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    source: &'static str,
    expected: &Arc<CancelToken>,
) {
    let release = super::super::zombie_foreground_release::release_cancelled_child_turn(
        shared,
        provider,
        channel,
        source,
        Some(expected),
    )
    .await;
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

pub(super) async fn complete_text_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    source: &'static str,
    termination_recorded: bool,
    expected: &Arc<CancelToken>,
) {
    crate::services::turn_cancel_finalizer::finalize_turn_cancel(
        crate::services::turn_cancel_finalizer::FinalizeTurnCancelRequest::from_text_stop(
            provider.clone(),
            channel,
            source,
            termination_recorded,
        ),
    );
    after_native_publish(shared, provider, channel, source, expected).await;
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::services::process::reaping::CommandReapExt;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use poise::serenity_prelude::{MessageId, UserId};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    #[tokio::test]
    async fn text_stop_releases_its_turn_when_the_cancelled_child_exits() {
        let _root = crate::services::discord::health::test_support::isolated_runtime_root();
        for (provider, channel, slash, reaped) in [
            (ProviderKind::Claude, 5_176_003, false, true),
            (ProviderKind::Codex, 5_176_004, true, true),
            (ProviderKind::Claude, 5_176_005, false, false),
        ] {
            let channel = ChannelId::new(channel);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let token = Arc::new(CancelToken::new());
            let parent = ChannelId::new(5_176_006);
            if slash {
                crate::services::discord::session_runtime::remember_thread_parent_for_tests(
                    channel, parent,
                );
                assert!(
                    shared
                        .mailbox(parent)
                        .try_start_turn(
                            Arc::new(CancelToken::new()),
                            UserId::new(7),
                            MessageId::new(71),
                        )
                        .await
                );
            }
            let mailbox = shared.mailbox(channel);
            assert!(
                mailbox
                    .try_start_turn(token.clone(), UserId::new(7), MessageId::new(70))
                    .await
            );
            let persistence = crate::services::discord::queue_dispatch::persistence_context(
                &shared, &provider, channel,
            );
            mailbox
                .replace_queue(
                    vec![ChannelMailboxRegistry::queued_for_test(9_001)],
                    persistence,
                )
                .await;
            let mut child = Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn_reaping()
                .unwrap();
            token.store_child_pid(child.id());
            child.track_cancel_token(Some(&token));
            let finished = shared.mailboxes.turn_finished(channel);
            let mut child = Some(child);
            let reply = if slash {
                run_slash_stop(&shared, &provider, channel).await
            } else {
                StopReply {
                    stop: turn_stop::begin_user_stop(&shared, &provider, channel, "!stop").await,
                    cancelled_herdr: None,
                }
            };
            assert!(
                matches!(&reply.stop, CommandStop::Stop(stop) if Arc::ptr_eq(stop.token(), &token))
            );
            if reaped {
                let (generation, mut exited) = token.child_exit_watch().unwrap();
                drop(child.take());
                tokio::time::timeout(
                    Duration::from_secs(5),
                    exited.wait_for(|seen| *seen == generation),
                )
                .await
                .unwrap()
                .unwrap();
                assert!(token.child_exit_matches(generation));
            }
            if slash {
                reply.finish(&shared, &provider, channel).await;
                assert!(shared.mailbox(parent).has_active_turn().await.unwrap());
            } else {
                complete_text_stop(&shared, &provider, channel, "!stop", true, &token).await;
            }
            if let Some(child) = child {
                assert!(
                    mailbox
                        .snapshot()
                        .await
                        .cancel_token
                        .is_some_and(|held| Arc::ptr_eq(&held, &token))
                );
                drop(child);
            }
            tokio::time::timeout(Duration::from_secs(5), finished.wait())
                .await
                .expect("the stopped turn lets go once its child is gone");
            assert!(mailbox.snapshot().await.cancel_token.is_none());
            assert_eq!(mailbox.snapshot().await.intervention_queue.len(), 1);
        }
    }
}

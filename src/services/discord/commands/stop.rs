pub(in crate::services::discord) const STOPPING_RESPONSE: &str = "중지하고 있어요...";
pub(in crate::services::discord) const ALREADY_STOPPING_RESPONSE: &str = "이미 중지 중이에요.";
pub(in crate::services::discord) const HOST_REFUSED_STOP_RESPONSE: &str =
    "지금 멈출 턴을 찾지 못했어요. 방금 끝났거나 곧 시작할 수 있으니, 계속 돌면 다시 눌러 주세요.";

use super::super::{SharedData, turn_stop};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::provider::CancelToken;
use crate::services::session_forwarding::{ForwardCallerContext, forward_remote_cancel_if_needed};
use std::sync::Arc;
use turn_stop::{ChannelStop, CommandStop};

pub(super) const FORWARD_FAILED: &str =
    "중지 요청을 owner에 전달하지 못했어요. 잠시 후 다시 시도해 주세요.";
pub(super) const NO_ACTIVE_TURN_RESPONSE: &str = "중지할 활성 턴이 없어요.";
pub(super) const TEXT_STOP: &str = "!stop";

pub(super) async fn forward_cancel(
    forward: &ForwardCallerContext,
    channel: ChannelId,
) -> Result<Option<String>, (axum::http::StatusCode, String)> {
    let answer = forward_remote_cancel_if_needed(
        forward,
        &axum::http::HeaderMap::new(),
        &channel.to_string(),
        &serde_json::json!({"force": false}),
    )
    .await
    .map_err(|error| (error.status(), error.to_string()))?;
    Ok(answer.as_ref().map(remote_cancel_reply))
}

pub(in crate::services::discord) struct StopReply {
    stop: CommandStop,
    cancelled_hosted: Option<Arc<CancelToken>>,
}

pub(super) fn command_text(stop: &CommandStop) -> &'static str {
    match stop {
        CommandStop::Observed(sent) => turn_stop::observed_stop_text(*sent),
        CommandStop::Stop(_) => STOPPING_RESPONSE,
        #[cfg(unix)]
        CommandStop::Hosted(stop) => stop.reply(),
        CommandStop::AlreadyStopping => ALREADY_STOPPING_RESPONSE,
        CommandStop::HostRefused => HOST_REFUSED_STOP_RESPONSE,
        CommandStop::ActiveTurnRefused => {
            "이 세션의 호스트를 확인하지 못해 중지하지 않았어요. 턴은 계속 진행돼요."
        }
        CommandStop::NoActiveTurn => NO_ACTIVE_TURN_RESPONSE,
    }
}

impl StopReply {
    pub(in crate::services::discord) fn text(&self) -> &'static str {
        command_text(&self.stop)
    }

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
            CommandStop::Hosted(stop) => {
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

    pub(in crate::services::discord) async fn finish(
        self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
    ) {
        match (self.stop, self.cancelled_hosted) {
            (CommandStop::Stop(stop), _) => {
                finish_native_stop(shared, provider, channel, "/stop", stop).await;
            }
            #[cfg(unix)]
            (CommandStop::Hosted(_), Some(token)) => {
                super::super::zombie_foreground_release::release_cancelled_hosted_turn(
                    shared, provider, channel, &token,
                )
                .await;
            }
            _ => {}
        }
    }
}

pub(in crate::services::discord) async fn run_slash_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> StopReply {
    let (stop, cancelled_hosted) =
        turn_stop::judged_stop::begin_slash_stop(shared, provider, channel).await;
    StopReply {
        stop,
        cancelled_hosted,
    }
}

pub async fn run_hosted_cancel(
    registry: &crate::services::discord::health::HealthRegistry,
    provider: &ProviderKind,
    channel: u64,
) -> Option<serde_json::Value> {
    let channel = ChannelId::new(channel);
    let shared = registry
        .shared_for_provider_on_channel(provider, channel)
        .await?;
    let stop = ChannelStop::hosted_user_stop(&shared, provider, channel).await?;
    let reply = StopReply {
        stop,
        cancelled_hosted: None,
    };
    let wire = reply.wire();
    reply.finish(&shared, provider, channel).await;
    Some(wire)
}

#[cfg(unix)]
pub async fn run_hosted_agent_stop(
    registry: &crate::services::discord::health::HealthRegistry,
    expected: &crate::services::agents::turn::AgentHostedStop,
) -> Option<serde_json::Value> {
    let owner = &expected.execution.owner;
    let provider = ProviderKind::from_str(&owner.provider)?;
    let channel = owner.channel_id.parse::<u64>().ok().filter(|id| *id != 0)?;
    let channel = ChannelId::new(channel);
    let shared = registry
        .shared_for_provider_on_channel(&provider, channel)
        .await?;
    let stop = ChannelStop::hosted_agent_stop(&shared, &provider, channel, expected).await?;
    Some(
        StopReply {
            stop,
            cancelled_hosted: None,
        }
        .wire(),
    )
}

pub(in crate::services::discord) fn remote_cancel_reply(answer: &serde_json::Value) -> String {
    match answer.get("outcome") {
        Some(_) => holder_reply(answer),
        None => STOPPING_RESPONSE.to_owned(),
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
        ("herdr", "not_sent") if field("settlement") == "settled" => {
            "이미 끝난 작업을 확인하고 대기열을 열었어요."
        }
        ("herdr", "not_sent") if field("reason") == "unobserved" => {
            "작업 상태를 읽지 못해 중지 키를 보내지 않았어요. 터미널 창에서 상태를 확인해 주세요."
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
        ("stopping", _) => STOPPING_RESPONSE,
        ("already_stopping", _) => ALREADY_STOPPING_RESPONSE,
        ("host_refused", _) => HOST_REFUSED_STOP_RESPONSE,
        ("no_active_turn", _) => NO_ACTIVE_TURN_RESPONSE,
        _ => return format!("holder 노드가 중지를 거절했어요 ({}).", field("reason")),
    };
    fixed.to_owned()
}

pub(super) async fn finish_native_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    source: &'static str,
    stop: ChannelStop,
) {
    use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
    use crate::services::turn_cancel_finalizer::{FinalizeTurnCancelRequest, finalize_turn_cancel};

    let outcome = stop.stop(TmuxCleanupPolicy::PreserveSession, source).await;
    if source == TEXT_STOP {
        finalize_turn_cancel(FinalizeTurnCancelRequest::from_text_stop(
            provider.clone(),
            channel,
            source,
            outcome.termination_recorded,
        ));
    }
    let release = super::super::zombie_foreground_release::release_cancelled_child_turn(
        shared,
        provider,
        channel,
        source,
        Some(stop.token()),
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

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::domain::ids::{MessageId, UserId};
    use crate::services::discord::turn_finalizer::test_support::register_running_process;
    use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
    use std::time::Duration;

    #[tokio::test]
    async fn text_stop_releases_its_turn_when_the_cancelled_child_exits() {
        let _root = crate::services::discord::health::test_support::isolated_runtime_root();
        let provider = ProviderKind::Claude;
        for (channel, reaped) in [(5_176_003, true), (5_176_005, false)] {
            let channel = ChannelId::new(channel);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let token = Arc::new(CancelToken::new());
            let mailbox = shared.mailbox(channel);
            assert!(
                mailbox
                    .try_start_turn(token.clone(), UserId::new(7), MessageId::new(70))
                    .await
            );
            let persistence = crate::services::discord::queue_dispatch::persistence_context(
                &shared, &provider, channel,
            );
            let waiting = crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                serde_json::from_value(serde_json::json!({"author_id": 7, "message_id": 9001, "source_message_ids": [9001], "channel_id": channel.get(), "queued_generation": 1, "text": "waiting"})).unwrap(),
                std::time::SystemTime::now(), std::time::Instant::now(),
            );
            admit_v2_fixture(&mailbox, channel, waiting, &persistence)
                .await
                .unwrap();
            let mut child = register_running_process(&token);
            child.track_cancel_token(Some(&token));
            let finished = shared.mailboxes.turn_finished(channel);
            let mut child = Some(child);
            let CommandStop::Stop(stop) =
                turn_stop::begin_user_stop(&shared, &provider, channel, TEXT_STOP).await
            else {
                panic!("text stop must cancel the active turn");
            };
            assert!(Arc::ptr_eq(stop.token(), &token));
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
            finish_native_stop(&shared, &provider, channel, TEXT_STOP, stop).await;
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
            assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
        }
    }
}

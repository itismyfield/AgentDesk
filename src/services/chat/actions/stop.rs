pub(in crate::services::chat) use super::super::stop::{
    ALREADY_STOPPING_RESPONSE, STOPPING_RESPONSE,
};
pub(in crate::services::chat) const HOST_REFUSED_STOP_RESPONSE: &str =
    "지금 멈출 턴을 찾지 못했어요. 방금 끝났거나 곧 시작할 수 있으니, 계속 돌면 다시 눌러 주세요.";

use super::super::{
    Data, SharedData, mailbox_probe::mailbox_has_blocking_active_turn_or_unreachable,
    queue::input_owner::ingress, stop,
};
use super::{
    channel_control::{self, ChannelClearBody, Reply},
    session_owner::remote_clear_owner,
};
use crate::domain::ids::{ChannelId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::provider::CancelToken;
use crate::services::session_forwarding::{
    ForwardCallerContext, forward_remote_cancel_if_needed, revalidate_local_cancel_owner,
};
use crate::services::turn_summary_line::stopped_commands;
use std::sync::Arc;
use stop::{ChannelStop, CommandStop, HostedDelivery, HostedStop};

pub const FORWARD_FAILED: &str =
    "중지 요청을 담당 컴퓨터에 전달하지 못했어요. 잠시 후 다시 시도해 주세요.";
pub const NO_ACTIVE_TURN_RESPONSE: &str = "중지할 활성 턴이 없어요.";
const CONTINUATION_WITHDRAWN: &str = "이어가지 않을게요.";
const STOPPED_BEFORE_START: &str = "시작하기 전에 멈췄어요.";
const SUBAGENT_CARDS_CLOSED: &str = "하위 작업 응답 카드를 닫았어요. 중지 키는 보내지 않았어요. 계속 기다리면 터미널을 확인해 주세요.";
pub const TEXT_STOP: &str = "!stop";

pub const OFFLINE: &str = "담당 컴퓨터가 꺼져 있거나 연결되지 않아 중지 요청을 전달하지 못했어요.";
pub const UPGRADE: &str = "담당 컴퓨터에서 AgentDesk를 업데이트한 뒤 다시 시도해 주세요.";

pub async fn discord_stop(
    data: &Data,
    channel: ChannelId,
    actor: UserId,
    event: u64,
    text_stop: Option<CommandStop>,
) -> (String, Option<StopReply>) {
    let (shared, provider) = (&data.shared, &data.provider);
    let forward = ForwardCallerContext::from_live_globals(shared.pg_pool.clone());
    let id = channel.to_string();
    let notice = |message: &str| (message.to_owned(), None);
    let answer = forward_remote_cancel_if_needed(
        &forward,
        &axum::http::HeaderMap::new(),
        &id,
        &serde_json::json!({"force": false, "discord_stop": true, "discord_user": actor.get()}),
    )
    .await;
    match answer {
        Ok(Some(answer)) => {
            log_info_event!(
                "discord_cancel_acknowledged",
                channel_id = channel.get(),
                provider = provider.as_str(),
                status = "acknowledged",
            );
            return (remote_cancel_reply(&answer), None);
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%channel, %error, "remote cancel unavailable");
            let Some(peer) = error.context().get("remote_response") else {
                return notice(FORWARD_FAILED);
            };
            let code = peer["code"].as_str();
            if matches!(code, Some("worker_node_stale" | "worker_node_missing")) {
                return notice(OFFLINE);
            }
            if error.status() == axum::http::StatusCode::SERVICE_UNAVAILABLE
                && let Some(
                    "worker_api_base_url_missing"
                    | "trusted_forward_origin_missing"
                    | "session_forwarding_capability_missing",
                ) = code
                && let Some(target) = peer["owner_instance_id"].as_str()
            {
                let reply = forward_stop(data, channel, actor, event, Some(target)).await;
                return notice(reply.as_deref().unwrap_or(FORWARD_FAILED));
            }
            return notice(FORWARD_FAILED);
        }
    }
    let local = if let Some(stop) = text_stop {
        StopReply {
            stop,
            cancelled_hosted: None,
        }
    } else {
        if let Err(error) = revalidate_local_cancel_owner(&forward, &id, None).await {
            tracing::error!(%channel, %error, "stop owner moved before local mutation");
            return notice("중지 요청 중 담당 컴퓨터가 바뀌었어요. 잠시 후 다시 시도해 주세요.");
        }
        run_slash_stop(shared, provider, channel, actor.get()).await
    };
    if matches!(
        local.stop,
        CommandStop::NoActiveTurn | CommandStop::HostRefused
    ) && let Some(answer) = forward_stop(data, channel, actor, event, None).await
    {
        return (answer, None);
    }
    (local.text(), Some(local))
}

async fn forward_stop(
    data: &Data,
    channel: ChannelId,
    actor: UserId,
    event: u64,
    expected: Option<&str>,
) -> Option<String> {
    let (shared, provider) = (&data.shared, &data.provider);
    let pool = shared.pg_pool.as_ref()?;
    if mailbox_has_blocking_active_turn_or_unreachable(shared, channel).await {
        return Some(FORWARD_FAILED.into());
    }
    if let Some(io) = shared.turn_io(channel)
        && ingress::command_thread(&io, channel).await.is_err()
    {
        return Some(FORWARD_FAILED.into());
    }
    let owner = match remote_clear_owner(shared, pool, provider, channel).await {
        Ok(Some(owner)) if expected.is_none_or(|id| id == owner) => owner,
        Ok(None) => return None,
        _ => return Some(FORWARD_FAILED.into()),
    };
    let body = ChannelClearBody {
        reason: "/stop".into(),
        provider: Some(provider.as_str().into()),
        discord_actor: Some(actor),
        cancel: None,
        idle_family: None,
    };
    let reply = channel_control::send(
        pool,
        &shared.token_hash,
        &owner,
        channel,
        body,
        None,
        &event.to_string(),
    )
    .await;
    Some(match reply {
        Ok(Reply(200, body, _)) if body["outcome"].is_string() => remote_cancel_reply(&body),
        Ok(Reply(400, _, _)) | Err("upgrade") => UPGRADE.into(),
        Err("offline") => OFFLINE.into(),
        _ => FORWARD_FAILED.into(),
    })
}

pub struct StopReply {
    stop: CommandStop,
    cancelled_hosted: Option<Arc<CancelToken>>,
}

pub fn command_text(stop: &CommandStop) -> String {
    match stop {
        CommandStop::Observed(sent) => stop::observed_stop_text(*sent),
        CommandStop::SubagentCardsClosed => SUBAGENT_CARDS_CLOSED,
        CommandStop::ContinuationWithdrawn => CONTINUATION_WITHDRAWN,
        CommandStop::StoppedBeforeStart(_) => STOPPED_BEFORE_START,
        CommandStop::Stop(_) => STOPPING_RESPONSE,
        #[cfg(unix)]
        CommandStop::Hosted(HostedStop::Requested(HostedDelivery::CommandsStopped(n))) => {
            return stopped_commands(*n as u64);
        }
        #[cfg(unix)]
        CommandStop::Hosted(stop) => stop.reply(),
        CommandStop::AlreadyStopping => ALREADY_STOPPING_RESPONSE,
        CommandStop::HostRefused => HOST_REFUSED_STOP_RESPONSE,
        CommandStop::ActiveTurnRefused => {
            "이 세션의 호스트를 확인하지 못해 중지하지 않았어요. 턴은 계속 진행돼요."
        }
        CommandStop::NoActiveTurn => NO_ACTIVE_TURN_RESPONSE,
    }
    .to_owned()
}

impl StopReply {
    pub fn text(&self) -> String {
        command_text(&self.stop)
    }

    pub(super) fn wire(&self) -> serde_json::Value {
        let outcome =
            |outcome: &str| serde_json::json!({"outcome": outcome, "effect_started": false});
        match &self.stop {
            CommandStop::Observed(sent) => {
                serde_json::json!({"outcome": if *sent {"native_pending"} else {"unconfirmed"},
                    "intent": if *sent {"recorded"} else {"refused"}, "effect_started": sent})
            }
            CommandStop::Stop(_) => {
                serde_json::json!({"outcome": "stopping", "intent": "recorded", "effect_started": true})
            }
            #[cfg(unix)]
            CommandStop::Hosted(stop) => {
                let seen = stop.observation();
                let mut answer = serde_json::json!({"outcome": "herdr", "intent": seen.intent,
                    "delivery": seen.delivery, "reason": seen.reason,
                    "settlement": seen.settlement, "effect_started": seen.delivery != "not_sent"});
                if let HostedStop::Requested(HostedDelivery::CommandsStopped(n)) = stop {
                    answer["stopped_commands"] = (*n).into();
                }
                answer
            }
            CommandStop::AlreadyStopping => serde_json::json!({
                "outcome": "already_stopping", "intent": "already_recorded", "effect_started": false
            }),
            CommandStop::SubagentCardsClosed => outcome("subagent_cards_closed"),
            CommandStop::ContinuationWithdrawn => outcome("continuation_withdrawn"),
            CommandStop::StoppedBeforeStart(_) => {
                serde_json::json!({"outcome": "stopped_before_start",
                "intent": "recorded", "settlement": "settled", "effect_started": true})
            }
            CommandStop::HostRefused | CommandStop::ActiveTurnRefused => outcome("host_refused"),
            CommandStop::NoActiveTurn => outcome("no_active_turn"),
        }
    }

    pub(super) async fn finish_wire(
        self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> serde_json::Value {
        let wire = self.wire();
        if let CommandStop::StoppedBeforeStart(events) = self.stop {
            let shared = shared.clone();
            tokio::spawn(async move {
                super::super::apply_queue_exit_feedback(&shared, channel, &events).await
            });
        } else {
            self.finish(shared, provider, channel).await;
        }
        wire
    }

    pub async fn finish(
        self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
    ) {
        match (self.stop, self.cancelled_hosted) {
            (CommandStop::StoppedBeforeStart(events), _) => {
                super::super::apply_queue_exit_feedback(shared, channel, &events).await;
            }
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

pub async fn run_slash_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    actor: u64,
) -> StopReply {
    let (stop, cancelled_hosted) =
        stop::judged_stop::begin_slash_stop(shared, provider, channel, actor).await;
    StopReply {
        stop,
        cancelled_hosted,
    }
}

pub async fn run_hosted_cancel(
    registry: &crate::services::chat::status::HealthRegistry,
    provider: &ProviderKind,
    channel: u64,
    until: Option<std::time::Instant>,
) -> Option<serde_json::Value> {
    let channel = ChannelId::new(channel);
    let shared = registry
        .shared_for_provider_on_channel(provider, channel)
        .await?;
    let stop = ChannelStop::hosted_user_stop(&shared, provider, channel, until).await?;
    let reply = StopReply {
        stop,
        cancelled_hosted: None,
    };
    Some(reply.finish_wire(&shared, provider, channel).await)
}

#[cfg(unix)]
pub async fn run_hosted_agent_stop(
    registry: &crate::services::chat::status::HealthRegistry,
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

pub(in crate::services::chat) fn remote_cancel_reply(answer: &serde_json::Value) -> String {
    match answer.get("outcome") {
        Some(_) => holder_reply(answer),
        None if answer["already_absent"] == true => NO_ACTIVE_TURN_RESPONSE.to_owned(),
        None => STOPPING_RESPONSE.to_owned(),
    }
}

fn holder_reply(answer: &serde_json::Value) -> String {
    if answer["outcome"] == "unconfirmed" && answer["notice"] == false {
        return "같은 중지 요청의 결과를 이미 안내했어요.".into();
    }
    let field = |key: &str| answer[key].as_str().unwrap_or_default();
    let fixed = match (field("outcome"), field("delivery")) {
        ("herdr", "sent") => match answer["stopped_commands"].as_u64() {
            Some(n @ 1..) => return stopped_commands(n),
            _ => STOPPING_RESPONSE,
        },
        ("native_pending" | "stopping", _) => STOPPING_RESPONSE,
        ("herdr", "not_sent") => {
            let verdict = if field("settlement") == "settled" {
                HostedStop::Settled
            } else if let Ok(reason) = serde::Deserialize::deserialize(&answer["reason"]) {
                match field("intent") {
                    "recorded" => HostedStop::Requested(HostedDelivery::NotSent(reason)),
                    "already_recorded" => HostedStop::AlreadyRequested,
                    _ => HostedStop::Refused(reason),
                }
            } else {
                return format!("중지 키를 보내지 않았어요 ({}).", field("reason"));
            };
            verdict.reply()
        }
        ("herdr" | "unconfirmed", _) => stop::observed_stop_text(false),
        ("subagent_cards_closed", _) => SUBAGENT_CARDS_CLOSED,
        ("continuation_withdrawn", _) => CONTINUATION_WITHDRAWN,
        ("stopped_before_start", _) => STOPPED_BEFORE_START,
        ("completed", _) => "중지 대상 작업이 이미 끝났거나 바뀌었어요.",
        ("already_stopping", _) => ALREADY_STOPPING_RESPONSE,
        ("host_refused", _) => HOST_REFUSED_STOP_RESPONSE,
        ("no_active_turn", _) => NO_ACTIVE_TURN_RESPONSE,
        _ => return format!("담당 컴퓨터가 중지를 거절했어요 ({}).", field("reason")),
    };
    fixed.to_owned()
}

async fn reply_to_text_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    local: Option<CommandStop>,
    reply: impl Future,
) {
    if let Some(CommandStop::StoppedBeforeStart(events)) = local {
        let _ = reply.await;
        return super::super::apply_queue_exit_feedback(shared, channel, &events).await;
    }
    let finish = async {
        if let Some(CommandStop::Stop(stop)) = local {
            finish_native_stop(shared, provider, channel, TEXT_STOP, stop).await;
        }
    };
    let _ = futures::future::join(reply, finish).await;
}

pub async fn text_stop<F: Future>(
    data: &Data,
    channel: ChannelId,
    actor: UserId,
    event: u64,
    send: impl FnOnce(String) -> F,
) {
    let (shared, provider) = (&data.shared, &data.provider);
    let local = stop::begin_user_stop(shared, provider, channel, TEXT_STOP, actor.get()).await;
    let (reply, local) = if matches!(local, CommandStop::NoActiveTurn | CommandStop::HostRefused)
        && shared.pg_pool.is_some()
    {
        let (reply, _) = discord_stop(data, channel, actor, event, Some(local)).await;
        (reply, None)
    } else {
        (command_text(&local), Some(local))
    };
    reply_to_text_stop(shared, provider, channel, local, send(reply)).await;
}

async fn finish_native_stop(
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
    use crate::services::chat::finish::test_support::{end_process, register_running_process};
    use crate::services::chat::{self, terminal::relay_e2e::discord_mock};
    use crate::services::cluster::intake_router_hook::owner_record;
    use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
    use std::time::Duration;

    async fn stop_once(data: &chat::Data, channel: ChannelId, user: UserId) -> String {
        let (answer, local) = discord_stop(data, channel, user, 60163003, None).await;
        if let Some(reply) = local {
            reply.finish(&data.shared, &data.provider, channel).await;
        }
        answer
    }

    #[test]
    fn forwarding_preserves_unconfirmed_and_duplicate_stop_notices() {
        use stop::codex_stop_delivery::{HostedDelivery, HostedNotSent, HostedStop};

        let uncertain = command_text(&CommandStop::Observed(false));
        let duplicate = command_text(&CommandStop::AlreadyStopping);
        assert_ne!(uncertain, STOPPING_RESPONSE);
        assert_ne!(uncertain, duplicate);
        let check = |verdict| {
            let reply = StopReply {
                stop: CommandStop::Hosted(verdict),
                cancelled_hosted: None,
            };
            assert_eq!(
                remote_cancel_reply(&reply.wire()),
                reply.text(),
                "{verdict:?}"
            );
            reply.text()
        };
        assert_eq!(
            check(HostedStop::Requested(HostedDelivery::Indeterminate)),
            uncertain
        );
        assert_eq!(check(HostedStop::AlreadyRequested), duplicate);
        assert_eq!(
            check(HostedStop::Refused(HostedNotSent::Duplicate)),
            duplicate
        );
        check(HostedStop::Settled);
        assert!(check(HostedStop::Requested(HostedDelivery::CommandsStopped(2))).contains("2개"));
        use HostedNotSent::*;
        for reason in [
            Idle,
            Unobserved,
            Pending,
            Generation,
            Identity,
            Holder,
            Gate,
            SwitchOff,
            Duplicate,
            NotAdmitted,
            AuthorityUnavailable,
            SettlementUnavailable,
        ] {
            check(HostedStop::Requested(HostedDelivery::NotSent(reason)));
            check(HostedStop::Refused(reason));
        }
    }

    #[tokio::test]
    async fn slash_stop_distinguishes_offline_old_and_idle_owners_pg() {
        use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
        use axum::{Json, http::StatusCode, routing::post};
        use serde_json::json;

        let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let (db, pool) = chat::host_defer_gate::tests::postgres().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _trusted = allow_loopback_for_test(address);
        let origin = format!("http://{address}");
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config::Config::default();
        config.cluster.nodes.insert(
            "other".into(),
            crate::config::ClusterNodeConfig {
                trusted_forward_origin: Some(origin.clone()),
                allow_private_forwarding: true,
                allow_insecure_http_forwarding: true,
            },
        );
        crate::config_live_reload::install(config);
        let old = post(|| async {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid clear command"})),
            )
        });
        let idle =
            post(|| async { Json(json!({"outcome":"no_active_turn","effect_started":false})) });
        let app = axum::Router::new()
            .route("/api/channels/7912412/clear", old)
            .route("/api/channels/7912413/clear", idle);
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        sqlx::query("INSERT INTO worker_nodes(instance_id,status,capabilities,last_heartbeat_at) VALUES ('other','online',$1,now())")
            .bind(json!({"agentdesk_api":{"base_url":origin,"session_forwarding":true}})).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO sessions(session_key,provider,status,channel_id,instance_id,last_heartbeat) VALUES ('old-worker-stop','claude','turn_active','7912412','other',now())")
            .execute(&pool).await.unwrap();
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        shared.settings.write().await.owner_user_id = Some(100);
        let data = Data {
            shared,
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        };
        let mut answers = Vec::new();
        for (channel, owner) in [
            (7_912_411_u64, "offline"),
            (7_912_412, "other"),
            (7_912_413, "other"),
        ] {
            let id = owner_record::OwnerIdentity::new("claude", &channel.to_string());
            let mut tx = pool.begin().await.unwrap();
            owner_record::acquire_owner_in_tx(&mut tx, &id, owner)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            answers.push(stop_once(&data, ChannelId::new(channel), 100.into()).await);
        }
        assert!(answers[0].contains("꺼져"), "{answers:?}");
        assert!(answers[1].contains("업데이트"), "{answers:?}");
        assert_eq!(answers[2], "중지할 활성 턴이 없어요.");
        server.abort();
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn slash_stop_reaches_windows_owner_once_without_a_live_session_pg() {
        use crate::services::chat::{
            actions::channel_control::receiver::{consume, receive},
            pg_wakeup::{self, Topic},
            queue::cancel_backstop_test_support as wake,
        };
        use crate::services::cluster::readiness::boot_id;
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use std::sync::atomic::Ordering;

        let root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let _mac = root.set_value("AGENTDESK_INSTANCE_ID", "mac");
        let (db, pool) = chat::host_defer_gate::tests::postgres().await;
        let channel = ChannelId::new(7_912_401);
        let parent = ChannelId::new(7_912_400);
        chat::session_runtime::remember_thread_parent_for_tests(channel, parent);
        let user = UserId::new(100);
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        shared.settings.write().await.owner_user_id = Some(user.get());
        let data = chat::Data {
            shared,
            provider: ProviderKind::Claude,
            token: "test-token".into(),
        };
        let mock = discord_mock::DiscordMockState::new();
        let (proxy, gateway, _server) = discord_mock::start(mock).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        let _rest = chat::rest_for_test(ctx.http.clone());
        let registry = chat::outbound::registry::new_registry();
        let worker =
            chat::status::register_inject_runtime(&registry, &[channel.get()], Some(pool.clone()))
                .await;
        let id = owner_record::OwnerIdentity::new("claude", &channel.to_string());
        let mut tx = pool.begin().await.unwrap();
        owner_record::acquire_owner_in_tx(&mut tx, &id, "win")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let caps = serde_json::json!({"running_build":{"boot_id":boot_id()},"routing_owner":{"rest":["claude"]},
            "execution_readiness":{"os":"windows"},"intake_worker":{"features":["direct_relay_v1","channel_control_v1"]}});
        sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities) VALUES ('mac','online',now(),$1),('win','online',now(),$1)")
            .bind(caps).execute(&pool).await.unwrap();
        let token = Arc::new(CancelToken::new());
        chat::finish::test_support::register_ended_process(&token);
        let other = Arc::new(CancelToken::new());
        assert!(
            worker
                .mailbox(parent)
                .try_start_turn(other.clone(), user, 70.into())
                .await
        );
        let mailbox = worker.mailbox(channel);
        assert!(mailbox.try_start_turn(token.clone(), user, 71.into()).await);
        let unauthorized = ChannelClearBody {
            reason: "/stop".into(),
            provider: Some("claude".into()),
            discord_actor: Some(101.into()),
            cancel: None,
            idle_family: None,
        };
        let denied = receive(
            &registry,
            channel,
            &unauthorized,
            "api:mac",
            None,
            Some("win"),
            Some(&worker.token_hash),
        )
        .await;
        assert_eq!(denied.0, 403);
        assert!(!token.cancelled.load(Ordering::Acquire));
        let waiting = crate::services::turn_orchestrator::test_support::queue_input(
            72,
            user.get(),
            1,
            "next",
            std::time::Instant::now,
        );
        admit_v2_fixture(
            &mailbox,
            channel,
            waiting,
            &chat::queue_persistence_context(&worker, &data.provider, channel),
        )
        .await
        .unwrap();
        let kickoff = wake::KickoffCompletion::install(channel);
        let previous = wake::set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
        let _listener = await_within(pg_wakeup::listening_for_tests(&pool), WAIT_CAP).await;
        let mut posted = pg_wakeup::subscribe(&pool, Topic::ChannelControl);
        let slash = || stop_once(&data, channel, user);
        let mut action = std::pin::pin!(slash());
        let result = tokio::select! {
            result = &mut action => result,
            () = await_within(posted.changed(), WAIT_CAP) => {
                let _win = root.set_value("AGENTDESK_INSTANCE_ID", "win");
                consume(&pool, &registry, "win", &worker.token_hash, "claude").await.unwrap();
                action.await
            }
        };
        assert_eq!(result, STOPPING_RESPONSE);
        assert!(token.cancelled.load(Ordering::Acquire));
        kickoff.requests_processed(1, Duration::from_secs(5)).await;
        let next = Arc::new(CancelToken::new());
        assert!(mailbox.try_start_turn(next.clone(), user, 73.into()).await);
        assert_eq!(slash().await, STOPPING_RESPONSE);
        wake::set_owner_wake_for_tests(channel, previous);
        assert!(!next.cancelled.load(Ordering::Acquire));
        assert!(!other.cancelled.load(Ordering::Acquire));
        assert_eq!(
            chat::status::queue_texts(&worker, channel.get()).await,
            ["next"]
        );
        assert_eq!(wake::owner_wakes(channel), 1);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn text_stop_releases_its_turn_when_the_cancelled_child_exits() {
        let _root = crate::services::chat::status::test_support::isolated_runtime_root();
        let provider = ProviderKind::Claude;
        for (channel, reaped) in [(5_176_003, true), (5_176_005, false)] {
            let channel = ChannelId::new(channel);
            let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
            let token = Arc::new(CancelToken::new());
            let mailbox = shared.mailbox(channel);
            assert!(
                mailbox
                    .try_start_turn(token.clone(), UserId::new(7), MessageId::new(70))
                    .await
            );
            let persistence = crate::services::chat::queue_dispatch::persistence_context(
                &shared, &provider, channel,
            );
            let waiting = crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                serde_json::from_value(serde_json::json!({"author_id": 7, "message_id": 9001, "source_message_ids": [9001], "channel_id": channel.get(), "queued_generation": 1, "text": "waiting"})).unwrap(),
                std::time::SystemTime::now(), std::time::Instant::now(),
            );
            admit_v2_fixture(&mailbox, channel, waiting, &persistence)
                .await
                .unwrap();
            let child = register_running_process(&token);
            let finished = shared.mailboxes.turn_finished(channel);
            let mut child = Some(child);
            let CommandStop::Stop(stop) =
                stop::begin_user_stop(&shared, &provider, channel, TEXT_STOP, 7).await
            else {
                panic!("text stop must cancel the active turn");
            };
            assert!(Arc::ptr_eq(stop.token(), &token));
            if reaped {
                let (generation, mut exited) = token.child_exit_watch().unwrap();
                end_process(child.take().unwrap());
                token.note_child_exit_for_test();
                tokio::time::timeout(
                    Duration::from_secs(5),
                    exited.wait_for(|seen| *seen == generation),
                )
                .await
                .unwrap()
                .unwrap();
                assert!(token.child_exit_matches(generation));
            }
            let reply = async {
                if reaped {
                    tokio::time::timeout(Duration::from_secs(5), finished.wait())
                        .await
                        .expect("cleanup must release the turn while the reply is pending");
                }
            };
            reply_to_text_stop(
                &shared,
                &provider,
                channel,
                Some(CommandStop::Stop(stop)),
                reply,
            )
            .await;
            if let Some(child) = child {
                assert!(
                    mailbox
                        .snapshot()
                        .await
                        .cancel_token
                        .is_some_and(|held| Arc::ptr_eq(&held, &token))
                );
                end_process(child);
                token.note_child_exit_for_test();
            }
            tokio::time::timeout(Duration::from_secs(5), finished.wait())
                .await
                .expect("the stopped turn lets go once its child is gone");
            assert!(mailbox.snapshot().await.cancel_token.is_none());
            assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
        }
    }
}

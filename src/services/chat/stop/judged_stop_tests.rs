use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::domain::ids::{ChannelId, MessageId, UserId};

use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::actions::stop::{command_text, run_slash_stop};
use crate::services::chat::input::start::provider_dispatch::OwnerTurn;
use crate::services::chat::queue::waiting_inputs::list_waiting_inputs;
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::stop::judged_stop::{ChannelStop, CommandStop, begin_user_stop};
use crate::services::chat::stop::stop_host::tests::{
    Fixture, Mark, bound_token, mark, run, stop_cases,
};
use crate::services::provider::CancelToken;
use crate::services::turn_lifecycle::{
    TurnLifecycleTarget, stop_turn_preserving_queue_without_cancel_event,
};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, queued_head::v2::source_admission::Admitted, test_support::queue_item,
};

#[test]
fn stopping_a_root_permission_never_claims_an_unsent_interrupt_pg() {
    use crate::services::chat::button_cards::fixtures::with_desk;
    use crate::services::session_host::HostKind;
    with_desk(
        HostKind::HerdrCore,
        (86_030_090, None),
        false,
        async |desk| {
            let hook =
                desk.permission("Bash", serde_json::json!({"tool_input":{"command":"make"}}));
            let card = desk.shown(1).await;
            let stop = begin_user_stop(
                &desk.rig.shared,
                &ProviderKind::Claude,
                desk.rig.channel,
                "!stop",
                7,
            )
            .await;
            assert!(!matches!(stop, CommandStop::Observed(true)));
            if desk.keys().is_empty() {
                assert!(desk.press(1, &card, 1).await);
                let reply = hook.await.unwrap();
                assert_eq!(reply["hookSpecificOutput"]["decision"]["behavior"], "deny");
            } else {
                assert!(matches!(desk.keys().as_slice(), [key] if key == "esc" || key == "escape"));
                hook.abort();
            }
        },
    );
}

async fn runtime() -> (Arc<SharedData>, Arc<HealthRegistry>) {
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    (shared, registry)
}

async fn start(shared: &SharedData, channel: ChannelId, token: &Arc<CancelToken>) {
    let user_msg = MessageId::new(channel.get() + 1);
    let start = crate::services::chat::mailbox_try_start_turn;
    assert!(start(shared, channel, token.clone(), UserId::new(7), user_msg).await);
}

async fn mailbox_holds(shared: &SharedData, channel: ChannelId, token: &Arc<CancelToken>) -> bool {
    let snapshot = crate::services::chat::mailbox_snapshot(shared, channel).await;
    snapshot
        .cancel_token
        .is_some_and(|held| Arc::ptr_eq(&held, token))
}

#[tokio::test]
async fn stop_acknowledges_withdrawal_before_clearing_the_queue_marker() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let _ = shared
        .http
        .cached_bot_token
        .set("Bot test-token".to_string());
    let channel = ChannelId::new(100_000_013_023_190);
    let mailbox = queued_pair(&shared, channel).await;
    let reply = run_slash_stop(&shared, &shared.provider, channel, 101).await;
    assert_eq!(reply.text(), "시작하기 전에 멈췄어요.");
    assert_eq!(waiting(&mailbox).await, [channel.get() + 2]);
    let marks = || {
        shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| {
                op.target.channel_id == channel
                    && op.target.message_id.get() == channel.get() + 1
                    && op.add
                    && op.emoji == '🚫'
            })
            .count()
    };
    assert_eq!(marks(), 0);
    reply.finish(&shared, &shared.provider, channel).await;
    assert_eq!(marks(), 1);
}

#[tokio::test]
async fn a_fenced_stop_leaves_every_other_execution_running() {
    use crate::services::turn_orchestrator::FENCED_EXECUTION;
    let (shared, registry) = runtime().await;
    let (channel, idle) = (ChannelId::new(7_340_931), ChannelId::new(7_340_932));
    let token = Arc::new(CancelToken::new());
    start(&shared, channel, &token).await;
    let active = MessageId::new(channel.get() + 1);
    for (channel, fence) in [(channel, MessageId::new(1)), (idle, active)] {
        let target = TurnLifecycleTarget {
            provider: Some(ProviderKind::Claude),
            channel_id: Some(channel),
            tmux_name: String::new(),
        };
        let stop = stop_turn_preserving_queue_without_cancel_event(
            Some(registry.as_ref()),
            &target,
            "fenced",
        );
        let stopped = FENCED_EXECUTION.scope(fence, stop).await;
        assert!(stopped.host_guard_kept(), "{stopped:?}");
    }
    assert!(!token.cancelled.load(Ordering::SeqCst));
    assert!(mailbox_holds(&shared, channel, &token).await);
    let judge = ChannelStop::judge(&shared, &ProviderKind::Claude, channel, None);
    let judged = FENCED_EXECUTION.scope(active, judge).await;
    assert!(judged.is_ok_and(|stop| stop.is_some()));
}

#[test]
fn a_preserve_stop_keeps_a_turn_on_another_host_before_any_write() {
    let _fx = Fixture::new();
    run(async {
        tokio::time::pause();
        let (shared, registry) = runtime().await;
        let mut n = 0;
        for (host, named) in stop_cases() {
            n += 1;
            let channel = ChannelId::new(5_340_610_000 + n * 10);
            let name = format!("AgentDesk-claude-p6asb-tl-{n}");
            mark(&name, host);
            let token = bound_token(&ProviderKind::Claude, &name);
            start(&shared, channel, &token).await;
            let target = TurnLifecycleTarget {
                provider: Some(ProviderKind::Claude),
                channel_id: Some(channel),
                tmux_name: if named { name.clone() } else { String::new() },
            };
            let result = stop_turn_preserving_queue_without_cancel_event(
                Some(registry.as_ref()),
                &target,
                "p6asb",
            )
            .await;

            let case = format!("{host:?} named={named}");
            assert!(result.host_guard_kept(), "{case}");
            assert!(!token.cancelled.load(Ordering::SeqCst), "{case}");
            let reply = crate::services::chat::actions::stop::run_slash_stop(
                &shared,
                &ProviderKind::Claude,
                channel,
                101,
            )
            .await;
            assert!(
                reply.text().contains("턴은 계속 진행돼요"),
                "{case}: {}",
                reply.text()
            );
            reply.finish(&shared, &ProviderKind::Claude, channel).await;
            assert!(mailbox_holds(&shared, channel, &token).await, "{case}");
        }
        assert_eq!(n, 10);
    });
}

#[test]
fn a_finished_turn_on_another_host_has_no_active_turn_to_stop() {
    let _fx = Fixture::new();
    run(async {
        let (shared, _registry) = runtime().await;
        let provider = ProviderKind::Claude;
        for (n, finished, answer) in [
            (0, true, "중지할 활성 턴이 없어요."),
            (
                1,
                false,
                "이 세션의 호스트를 확인하지 못해 중지하지 않았어요. 턴은 계속 진행돼요.",
            ),
        ] {
            let channel = ChannelId::new(5_340_620_000 + n * 10);
            let name = format!("AgentDesk-claude-i9737-{n}");
            mark(&name, Mark::Hosted);
            let token = bound_token(&provider, &name);
            start(&shared, channel, &token).await;
            if finished {
                token.mark_completion_cleanup();
            }

            let typed = begin_user_stop(&shared, &provider, channel, "!stop", 7).await;
            let slash = crate::services::chat::actions::stop::run_slash_stop;
            let slash = slash(&shared, &provider, channel, 101).await;

            assert_eq!(slash.text(), answer);
            assert_eq!(matches!(typed, CommandStop::NoActiveTurn), finished);
            assert_eq!(matches!(typed, CommandStop::ActiveTurnRefused), !finished);
            assert!(!token.cancelled.load(Ordering::SeqCst));
            assert!(mailbox_holds(&shared, channel, &token).await);
        }
    });
}

#[test]
fn a_judged_cancel_leaves_a_turn_that_replaced_the_judged_one() {
    let _fx = Fixture::new();
    run(async {
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let channel = ChannelId::new(5_340_640_000);
        let name = "AgentDesk-claude-p6asb-cas";
        mark(name, Mark::Absent);
        let judged = bound_token(&ProviderKind::Claude, name);
        start(&shared, channel, &judged).await;
        let judge = ChannelStop::judge(&shared, &ProviderKind::Claude, channel, None);
        let stop = judge.await.expect("a judged turn").expect("an active turn");
        let finish = crate::services::chat::mailbox_finish_turn;
        finish(&shared, &ProviderKind::Claude, channel).await;
        let next = bound_token(&ProviderKind::Claude, name);
        start(&shared, channel, &next).await;

        assert!(stop.cancel().await.token.is_none());

        assert!(!next.cancelled.load(Ordering::SeqCst));
        assert!(mailbox_holds(&shared, channel, &next).await);
    });
}

async fn stop_reply(shared: &Arc<SharedData>, channel: ChannelId, slash: bool) -> String {
    let provider = &shared.provider;
    if slash {
        run_slash_stop(shared, provider, channel, 101).await.text()
    } else {
        command_text(&begin_user_stop(shared, provider, channel, "!stop", 7).await)
    }
}

async fn queued_pair(shared: &SharedData, channel: ChannelId) -> ChannelMailboxHandle {
    let mailbox = shared.mailbox(channel);
    let queue = shared.queue_persistence_context(&shared.provider);
    mailbox.v2_ensure_channel(&queue, channel).await.unwrap();
    for id in [channel.get() + 1, channel.get() + 2] {
        let item = queue_item(channel.get(), id, 7, 1, "queued");
        assert_eq!(
            mailbox.v2_admit_ticket(item, id.to_string()).await.unwrap(),
            Admitted::Queued
        );
    }
    mailbox
}

async fn waiting(mailbox: &ChannelMailboxHandle) -> Vec<u64> {
    list_waiting_inputs(mailbox)
        .await
        .unwrap()
        .into_iter()
        .rev()
        .map(|item| item.message_id)
        .collect()
}

#[tokio::test]
async fn stop_after_admission_survives_restart_and_keeps_later_inputs() {
    use crate::services::chat::finish::done_ledger::settled_user_msg_ids;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let provider = ProviderKind::Antigravity;
    let runtime = || {
        let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        shared
    };
    for slash in [false, true] {
        let id = if slash { 13_023_010 } else { 13_023_020 };
        let channel = ChannelId::new(id);
        let shared = runtime();
        let mailbox = queued_pair(&shared, channel).await;
        let other = queued_pair(&shared, ChannelId::new(id + 100)).await;
        assert_eq!(
            stop_reply(&shared, channel, slash).await,
            "시작하기 전에 멈췄어요."
        );
        let later = queue_item(id, id + 3, 7, 1, "later");
        mailbox
            .v2_admit_ticket(later, (id + 3).to_string())
            .await
            .unwrap();
        assert_eq!(waiting(&mailbox).await, [id + 2, id + 3]);
        assert_eq!(waiting(&other).await, [id + 101, id + 102]);
        drop((shared, mailbox, other));

        let restarted = runtime();
        let mailbox = restarted.mailbox(channel);
        let queue = restarted.queue_persistence_context(&provider);
        assert!(mailbox.v2_adopt_kept_file(&queue, channel).await.unwrap());
        assert!(settled_user_msg_ids(&provider, id).contains(&(id + 1)));
        let replay = queue_item(id, id + 1, 7, 1, "queued");
        assert_eq!(
            mailbox
                .v2_admit_ticket(replay, (id + 1).to_string())
                .await
                .unwrap(),
            Admitted::Duplicate
        );
        assert_eq!(waiting(&mailbox).await, [id + 2, id + 3]);
        let (next, _result) = OwnerTurn::claimed_for_test(&restarted, channel).await;
        assert_eq!(next.claim().front().1.message_id, id + 2);
    }
}

#[tokio::test]
async fn claimed_stop_and_start_serialize_without_losing_the_next_input() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    #[derive(Clone, Copy)]
    enum Order {
        Stopped,
        StartingDuringStop,
        Started,
        QueueApi,
    }
    use Order::*;
    let cases = [false, true].into_iter().flat_map(|slash| {
        [Stopped, StartingDuringStop, Started, QueueApi].map(|order| (slash, order))
    });
    for (index, (slash, order)) in cases.enumerate() {
        let id = 13_023_200 + 10 * index as u64;
        let channel = ChannelId::new(id);
        let mailbox = queued_pair(&shared, channel).await;
        let (turn, _result) = OwnerTurn::claimed_for_test(&shared, channel).await;
        let token = Arc::new(CancelToken::new());
        let front = turn.claim().front().clone();
        let queue = shared.queue_persistence_context(&shared.provider);
        let start = mailbox.try_start_owner_front(
            (token.clone(), UserId::new(7)),
            front.clone(),
            queue.clone(),
        );
        let stop = stop_reply(&shared, channel, slash);
        let (result, answer) = match order {
            Stopped => {
                let answer = stop.await;
                (start.await, answer)
            }
            StartingDuringStop => {
                let (answer, result) = tokio::join!(biased; stop, start);
                (result, answer)
            }
            Started => tokio::join!(biased; start, stop),
            QueueApi => {
                let result = start.await;
                let until =
                    slash.then(|| std::time::Instant::now() + std::time::Duration::from_secs(5));
                let stop = ChannelStop::hosted_user_stop(&shared, &shared.provider, channel, until)
                    .await
                    .unwrap();
                (result, command_text(&stop))
            }
        };
        let start_first = !matches!(order, Stopped);
        assert_eq!(result.started, start_first);
        assert_eq!(token.cancelled.load(Ordering::Acquire), start_first);
        if start_first {
            assert_eq!(answer, crate::services::chat::stop::STOPPING_RESPONSE);
            assert!(mailbox_holds(&shared, channel, &token).await);
            let provider = shared.provider.clone();
            let stopped = token.clone();
            let producer = tokio::task::spawn_blocking(move || {
                turn.dispatch_before_host_ready(&provider, id, stopped)
                    .is_ok()
            });
            let (_tx, rx) = std::sync::mpsc::channel();
            let context = crate::services::chat::finish::execution_context::ExecutionContext::new(
                shared.provider.clone(),
                id,
                7,
                id + 1,
                "queued".into(),
            );
            crate::services::chat::input::start::writer_turn::finish(
                shared.clone(),
                token.clone(),
                context,
                rx,
                producer,
                false,
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(!mailbox_holds(&shared, channel, &token).await);
        } else {
            assert_eq!(answer, "시작하기 전에 멈췄어요.");
            assert_eq!(waiting(&mailbox).await, [id + 2]);
        }
        assert!(
            !mailbox
                .try_start_owner_front((token, UserId::new(7)), front, queue)
                .await
                .started
        );
        assert_eq!(waiting(&mailbox).await, [id + 2]);
        let (next, _next_result) = OwnerTurn::claimed_for_test(&shared, channel).await;
        let front = next.claim().front().clone();
        assert_eq!(front.1.message_id, id + 2);
        assert!(
            mailbox
                .try_start_owner_front(
                    (Arc::new(CancelToken::new()), UserId::new(7)),
                    front,
                    shared.queue_persistence_context(&shared.provider),
                )
                .await
                .started
        );
    }
}

#[tokio::test]
async fn overlapping_stops_cannot_withdraw_the_next_input() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(13_023_280);
    let mailbox = queued_pair(&shared, channel).await;
    let stop = |reason| begin_user_stop(&shared, &shared.provider, channel, reason, 7);
    let answers = tokio::join!(biased; stop("!stop"), stop("/stop"));
    use CommandStop::{NoActiveTurn, StoppedBeforeStart};
    assert!(matches!(
        answers,
        (StoppedBeforeStart(_), NoActiveTurn) | (NoActiveTurn, StoppedBeforeStart(_))
    ));
    assert_eq!(waiting(&mailbox).await, [channel.get() + 2]);
}

#[tokio::test]
async fn forwarded_stop_only_withdraws_person_input_including_continuation() {
    use crate::services::chat::actions::stop::{remote_cancel_reply, run_hosted_cancel};
    use std::time::{Duration, Instant};
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let (shared, registry) = runtime().await;
    let provider = &shared.provider;
    for (id, source) in [
        (13_023_301, "a2ui_card"),
        (13_023_302, "handoff"),
        (13_023_303, "routine-runtime"),
    ] {
        let channel = ChannelId::new(id);
        let mailbox = shared.mailbox(channel);
        let queue = shared.queue_persistence_context(provider);
        mailbox.v2_ensure_channel(&queue, channel).await.unwrap();
        let item = queue_item(id, id + 10, 7, 1, "continue");
        let context = serde_json::json!({
            "origin":"headless", "source":source, "request_owner":7,
            "metadata":{"human_input":{"source":source, "origin_id":format!("origin-{id}")}}
        });
        mailbox
            .v2_admit_ticket_with_context(item, id.to_string(), context)
            .await
            .unwrap();
        let _ = run_hosted_cancel(&registry, provider, id, None).await;
        assert_eq!(waiting(&mailbox).await, [id + 10]);
        let deadline = Some(Instant::now() + Duration::from_secs(5));
        let answer = run_hosted_cancel(&registry, provider, id, deadline).await;
        if source == "a2ui_card" {
            let answer = answer.unwrap();
            assert_eq!(remote_cancel_reply(&answer), "시작하기 전에 멈췄어요.");
            assert_eq!(answer["settlement"], "settled");
            assert!(waiting(&mailbox).await.is_empty());
        } else {
            assert_eq!(waiting(&mailbox).await, [id + 10]);
        }
    }
}

#[path = "native_stop_contract_tests.rs"]
mod native_contract;

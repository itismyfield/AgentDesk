use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::domain::ids::{ChannelId, MessageId, UserId};

use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::stop::judged_stop::{ChannelStop, CommandStop, begin_user_stop};
use crate::services::chat::stop::stop_host::tests::{
    Fixture, Mark, bound_token, mark, run, stop_cases,
};
use crate::services::provider::CancelToken;
use crate::services::turn_lifecycle::{
    TurnLifecycleTarget, stop_turn_preserving_queue_without_cancel_event,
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
                desk.permission("Bash", serde_json::json!({"tool_input":{"command":"make"},"permission_reason":"빌드 실행"}));
            let card = desk.shown(1).await;
            let stop = begin_user_stop(
                &desk.rig.shared,
                &ProviderKind::Claude,
                desk.rig.channel,
                "!stop",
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
    let shared = crate::services::chat::make_shared_data_for_tests();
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

            let typed = begin_user_stop(&shared, &provider, channel, "!stop").await;
            let slash = crate::services::chat::actions::stop::run_slash_stop;
            let slash = slash(&shared, &provider, channel).await;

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
        let shared = crate::services::chat::make_shared_data_for_tests();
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

#[path = "native_stop_contract_tests.rs"]
mod native_contract;

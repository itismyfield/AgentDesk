use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use crate::services::discord::health::HealthRegistry;
use crate::services::discord::turn_stop::judged_stop::{ChannelStop, CommandStop, begin_user_stop};
use crate::services::discord::turn_stop::stop_host::tests::{
    Fixture, Mark, SERVERS, Server, bound_token, generating_turn, mark, preserve_stop_cases, run,
};
use crate::services::discord::{SharedData, inflight};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_lifecycle::{TurnLifecycleTarget, stop_turn_preserving_queue};

async fn runtime() -> (Arc<SharedData>, Arc<HealthRegistry>) {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let registry = Arc::new(HealthRegistry::new());
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    (shared, registry)
}

async fn start(shared: &SharedData, channel: ChannelId, token: &Arc<CancelToken>) {
    let user_msg = MessageId::new(channel.get() + 1);
    let start = crate::services::discord::mailbox_try_start_turn;
    assert!(start(shared, channel, token.clone(), UserId::new(7), user_msg).await);
}

fn inflight_row(provider: &ProviderKind, channel: ChannelId, name: &str, compat: bool) -> PathBuf {
    let user_msg = channel.get() + 1;
    let row = inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg,
        user_msg + 1,
        "judged stop fixture".to_string(),
        None,
        Some(name.to_string()),
        None,
        Some("fifo".to_string()),
        0,
    );
    inflight::save_inflight_state_create_new(&row).expect("persist the inflight row");
    let root = inflight::inflight_runtime_root().expect("inflight root");
    let path = inflight::inflight_state_path(&root, provider, channel.get());
    if compat {
        let raw = std::fs::read_to_string(&path).unwrap();
        let mut raw: serde_json::Value = serde_json::from_str(&raw).unwrap();
        raw.as_object_mut().unwrap().remove("finalizer_turn_id");
        std::fs::write(&path, raw.to_string()).unwrap();
    }
    path
}

fn native_inflight_row(channel: ChannelId, token: &Arc<CancelToken>, session: &str) -> PathBuf {
    let path = inflight_row(&ProviderKind::Claude, channel, session, false);
    let mut row =
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).unwrap();
    row.turn_nonce = token.turn_nonce().map(str::to_owned);
    assert!(
        row.output_path.is_none(),
        "native prelaunch has no transcript path"
    );
    inflight::save_inflight_state(&row).unwrap();
    path
}

fn file_state(path: &PathBuf) -> Option<(Vec<u8>, std::time::SystemTime)> {
    let bytes = std::fs::read(path).ok()?;
    Some((bytes, std::fs::metadata(path).ok()?.modified().ok()?))
}

fn tombstone(channel: ChannelId) -> Option<Option<String>> {
    let stop = crate::services::discord::tmux::recent_turn_stop_for_channel(channel);
    stop.map(|stop| stop.tmux_session_name)
}

async fn mailbox_holds(shared: &SharedData, channel: ChannelId, token: &Arc<CancelToken>) -> bool {
    let snapshot = crate::services::discord::mailbox_snapshot(shared, channel).await;
    snapshot
        .cancel_token
        .is_some_and(|held| Arc::ptr_eq(&held, token))
}

#[tokio::test]
async fn a_fenced_stop_leaves_every_other_execution_running() {
    use crate::services::turn_orchestrator::FENCED_EXECUTION;
    let _root = crate::config::TestRuntimeRootGuard::new();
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
        let stop = stop_turn_preserving_queue(Some(registry.as_ref()), &target, "fenced");
        let stopped = FENCED_EXECUTION.scope(fence, stop).await;
        assert!(stopped.host_guard_kept(), "{stopped:?}");
    }
    assert!(!token.cancelled.load(Ordering::SeqCst));
    assert!(mailbox_holds(&shared, channel, &token).await);
    let judge = ChannelStop::judge(&shared, &ProviderKind::Claude, channel, None, false);
    let judged = FENCED_EXECUTION.scope(active, judge).await;
    assert!(judged.is_ok_and(|stop| stop.is_some()));
}

#[test]
fn a_preserve_stop_keeps_a_turn_on_another_host_before_any_write() {
    let fx = Fixture::new();
    run(async {
        tokio::time::pause();
        let (shared, registry) = runtime().await;
        let mut n = 0;
        for server in SERVERS {
            fx.serve(server);
            for (host, named) in preserve_stop_cases(server) {
                n += 1;
                let channel = ChannelId::new(5_340_610_000 + n * 10);
                let name = format!("AgentDesk-claude-p6asb-tl-{n}");
                mark(&name, host);
                let token = bound_token(&ProviderKind::Claude, &name);
                start(&shared, channel, &token).await;
                let row = inflight_row(&ProviderKind::Claude, channel, &name, true);
                let before = file_state(&row);
                let _ = fx.take_calls();
                let target = TurnLifecycleTarget {
                    provider: Some(ProviderKind::Claude),
                    channel_id: Some(channel),
                    tmux_name: if named { name.clone() } else { String::new() },
                };
                let result =
                    stop_turn_preserving_queue(Some(registry.as_ref()), &target, "p6asb").await;

                let case = format!("{server:?} {host:?} named={named}");
                let legacy = matches!(host, Mark::Absent);
                assert_eq!(result.host_guard_kept(), !legacy, "{case}");
                assert_eq!(token.cancelled.load(Ordering::SeqCst), legacy, "{case}");
                if legacy {
                    continue;
                }
                let reply = crate::services::discord::commands::stop::run_slash_stop(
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
                assert_eq!(tombstone(channel), None, "{case}");
                assert_eq!(file_state(&row), before, "{case}: no backfill");
                assert_eq!(fx.take_calls(), Vec::<String>::new(), "{case}");
            }
        }
        assert_eq!(n, 14);
    });
}

#[test]
fn a_finished_turn_on_another_host_has_no_active_turn_to_stop() {
    let fx = Fixture::new();
    fx.serve(Server::Live);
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
            mark(&name, Mark::Herdr);
            let token = bound_token(&provider, &name);
            start(&shared, channel, &token).await;
            if finished {
                token.mark_completion_cleanup();
            }

            let typed = begin_user_stop(&shared, &provider, channel, true, "!stop").await;
            let slash = crate::services::discord::commands::stop::run_slash_stop;
            let slash = slash(&shared, &provider, channel).await;

            assert_eq!(slash.text(), answer);
            assert_eq!(matches!(typed, CommandStop::NoActiveTurn), finished);
            assert_eq!(matches!(typed, CommandStop::ActiveTurnRefused), !finished);
            assert!(!token.cancelled.load(Ordering::SeqCst));
            assert!(mailbox_holds(&shared, channel, &token).await);
        }
    });
    assert_eq!(fx.take_calls(), Vec::<String>::new());
}

#[test]
fn a_judged_cancel_leaves_a_turn_that_replaced_the_judged_one() {
    let _fx = Fixture::new();
    run(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(5_340_640_000);
        let name = "AgentDesk-claude-p6asb-cas";
        mark(name, Mark::Absent);
        let judged = bound_token(&ProviderKind::Claude, name);
        start(&shared, channel, &judged).await;
        let judge = ChannelStop::judge(&shared, &ProviderKind::Claude, channel, None, false);
        let stop = judge.await.expect("a judged turn").expect("an active turn");
        let finish = crate::services::discord::mailbox_finish_turn;
        finish(&shared, &ProviderKind::Claude, channel).await;
        let next = bound_token(&ProviderKind::Claude, name);
        start(&shared, channel, &next).await;

        assert!(stop.cancel().await.token.is_none());

        assert!(!next.cancelled.load(Ordering::SeqCst));
        assert!(mailbox_holds(&shared, channel, &next).await);
        assert_eq!(tombstone(channel), None);
    });
}

#[path = "native_stop_contract_tests.rs"]
mod native_contract;

#[path = "native_stop_ownership_tests.rs"]
mod ownership;

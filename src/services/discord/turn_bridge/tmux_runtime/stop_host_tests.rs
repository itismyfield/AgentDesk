//! Stop host verdicts at the stop, bind, cleanup, release and runtime-clear entry points.
#![cfg(unix)]

use std::io::Write as _;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use crate::domain::lifecycle::InflightRestartMode;
use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::claude_tui::host_input::InputRefusal;
use crate::services::discord::turn_bridge::tmux_runtime::stop_host::{
    StopTarget, interrupt_unhosted,
};
use crate::services::discord::turn_bridge::tmux_runtime::{
    bind_cancel_token_tmux_runtime, stop_active_turn, stop_active_turn_on,
};
use crate::services::provider::cancel_token_cleanup::executor::{
    TmuxCleanupIntent, pid_kill_dispatches_for_test, take_requested_intents_for_test,
    tmux_kill_dispatches_for_test, with_executor_dispatch_seam,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::HostKind;
use crate::services::session_host::{HostError, HostMutation, HostRefusal};

use crate::services::discord::turn_bridge::tmux_runtime::stop_host::tests::*;

// A stop on a session whose marker is not tmux sends no key, signal, PID probe or kill on any
// tmux condition, still raises the cancel flag, and asks the executor only to preserve.
#[test]
fn a_stop_on_another_host_reaches_no_tmux_signal_or_kill() {
    let fx = Fixture::new();
    let drain = InflightRestartMode::DrainRestart;
    let policies = [
        TmuxCleanupPolicy::PreserveSession,
        TmuxCleanupPolicy::PreserveSessionAndInflight {
            restart_mode: drain,
        },
        TmuxCleanupPolicy::CleanupSession {
            termination_reason_code: Some("test_stop"),
        },
    ];
    let providers = [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Qwen,
    ];
    with_executor_dispatch_seam(|| {
        run(async {
            let mut n = 0;
            for server in SERVERS {
                fx.serve(server);
                for host in NOT_TMUX {
                    for provider in &providers {
                        for policy in policies {
                            n += 1;
                            let name = format!("AgentDesk-{}-p6ao-stop-{n}", provider.as_str());
                            mark(&name, host);
                            let token = bound_token(provider, &name);
                            token.store_child_pid(fx.pid());
                            let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
                            let handle =
                                crate::services::session_backend::SessionHandle::TestProcess {
                                    pid: fx.pid(),
                                    alive: alive.clone(),
                                };
                            crate::services::session_backend::insert_process_session(
                                name.clone(),
                                handle,
                            );
                            take_requested_intents_for_test();

                            let recorded =
                                stop_active_turn(provider, &token, policy, "explicit_stop").await;

                            let case = format!("{server:?} {host:?} {provider:?} {policy:?}");
                            assert!(!recorded, "{case}");
                            assert_eq!(fx.take_calls(), Vec::<String>::new(), "{case}");
                            assert_eq!(fx.take_sigints(), 0, "{case}");
                            assert!(alive.load(Ordering::SeqCst), "{case}");
                            assert!(
                                !crate::services::session_backend::process_session_was_stopped(
                                    &name
                                ),
                                "{case}"
                            );
                            assert!(token.cancelled.load(Ordering::SeqCst), "{case}");
                            assert_eq!(token.restart_mode(), policy.preserves_inflight(), "{case}");
                            let intents = take_requested_intents_for_test();
                            assert_eq!(intents, vec![TmuxCleanupIntent::PreserveSession], "{case}");
                            assert_eq!(token.child_pid_value(), Some(fx.pid()), "{case}");
                            crate::services::session_backend::remove_process_session(&name);
                        }
                    }
                }
            }
            assert_eq!(pid_kill_dispatches_for_test(), 0);
            assert_eq!(tmux_kill_dispatches_for_test(), 0);

            // The same stop on a legacy session reaches the pane, so the log above saw no call.
            for server in SERVERS {
                fx.serve(server);
                let name = format!("AgentDesk-codex-p6ao-legacy-{server:?}");
                mark(&name, Mark::Absent);
                let token = bound_token(&ProviderKind::Codex, &name);
                let policy = TmuxCleanupPolicy::PreserveSession;
                stop_active_turn(&ProviderKind::Codex, &token, policy, "explicit_stop").await;
                let calls = fx.take_calls();
                assert!(
                    calls.iter().any(|call| call.starts_with("send-keys")),
                    "{server:?} {calls:?}"
                );
            }
        })
    });
}

/// A legacy-bound token holding the stand-in's PID, whose marker then turns to `host`.
fn registered_then_moved(fx: &Fixture, name: &str, host: Mark) -> Arc<CancelToken> {
    fx.serve(Server::Live);
    mark(name, Mark::Absent);
    let token = Arc::new(CancelToken::new());
    bind_cancel_token_tmux_runtime(&ProviderKind::Codex, &token, name, "test");
    assert_eq!(
        token.child_pid_value(),
        Some(fx.pid()),
        "the bind registered the PID"
    );
    let _ = fx.take_calls();
    mark(name, host);
    token
}

/// A Herdr host recording each operation, answering with the scripted capture and key result.
async fn herdr_stop(target: &StopTarget, token: &Arc<CancelToken>) {
    let policy = TmuxCleanupPolicy::PreserveSession;
    stop_active_turn_on(
        target,
        &ProviderKind::Claude,
        token,
        policy,
        "explicit_stop",
    )
    .await;
}

// Codex and Qwen on Herdr are refused before any I/O: no host, E7 or tmux call.
#[test]
fn a_herdr_stop_for_another_provider_is_refused_before_any_io() {
    let fx = Fixture::new();
    run(async {
        for provider in [ProviderKind::Codex, ProviderKind::Qwen] {
            let session = format!("AgentDesk-{}-p6ao-herdr", provider.as_str());
            let token = bound_token(&provider, &session);
            let host = FakeHerdr::new(Ok(HostMutation::Confirmed));
            let target = herdr_target(&provider, &session, host.clone(), Ok(()));
            assert!(matches!(target, StopTarget::Refused { .. }), "{provider:?}");
            let policy = TmuxCleanupPolicy::PreserveSession;
            stop_active_turn_on(&target, &provider, &token, policy, "explicit_stop").await;
            assert!(host.ops.lock().unwrap().is_empty(), "{provider:?}");
            assert!(token.cancelled.load(Ordering::SeqCst));
            assert_eq!(fx.take_calls(), Vec::<String>::new());
        }
    });
}

/// A channel `channel_name` maps to, holding a provider session, history and a busy turn
/// bound to its tmux name, plus a live process session the reset would kill.
async fn seeded_runtime_channel(
    shared: &crate::services::discord::SharedData,
    channel: ChannelId,
    channel_name: &str,
    pid: u32,
) -> (String, Arc<CancelToken>, Arc<std::sync::atomic::AtomicBool>) {
    use crate::services::discord::host_defer_gate::tests::map_channel;
    map_channel(shared, channel, channel_name).await;
    let name = ProviderKind::Claude.build_tmux_session_name(channel_name);
    let mut core = shared.core.lock().await;
    let session = core.sessions.get_mut(&channel).unwrap();
    session.session_id = Some("sid".into());
    session.history.push(crate::ui::ai_screen::HistoryItem {
        item_type: crate::ui::ai_screen::HistoryType::User,
        content: "kept".into(),
    });
    drop(core);
    let token = bound_token(&ProviderKind::Claude, &name);
    let start = crate::services::discord::mailbox_try_start_turn(
        shared,
        channel,
        token.clone(),
        UserId::new(7),
        MessageId::new(channel.get() + 1),
    );
    assert!(start.await, "the seeded turn starts");
    let alive = crate::services::discord::admin_host_guard::tests::process(&name, pid);
    (name, token, alive)
}

/// Whether the channel still holds its session, history, uncleared flag and busy turn.
async fn runtime_kept(
    shared: &crate::services::discord::SharedData,
    channel: ChannelId,
    token: &CancelToken,
) -> bool {
    let snapshot = crate::services::discord::mailbox_snapshot(shared, channel).await;
    let core = shared.core.lock().await;
    let session = core.sessions.get(&channel).unwrap();
    session.session_id.as_deref() == Some("sid")
        && session.history.len() == 1
        && !session.cleared
        && snapshot.cancel_token.is_some()
        && !token.cancelled.load(Ordering::SeqCst)
}

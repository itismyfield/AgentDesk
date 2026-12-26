#![cfg(unix)]

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::discord::turn_stop::stop_host::tests::*;
use crate::services::discord::turn_stop::{stop_active_turn, stop_active_turn_with_outcome};
use crate::services::provider::cancel_token_cleanup::executor::{
    TmuxCleanupIntent, pid_kill_dispatches_for_test, take_requested_intents_for_test,
    tmux_kill_dispatches_for_test, with_executor_dispatch_seam,
};
use crate::services::provider::{CancelToken, ProviderKind};

#[test]
fn a_stop_on_another_host_reaches_no_tmux_signal_or_kill() {
    let mut fx = Fixture::new();
    let policies = [
        TmuxCleanupPolicy::PreserveSession,
        TmuxCleanupPolicy::PreserveSessionForQueue,
        TmuxCleanupPolicy::CleanupSession {
            termination_reason_code: Some("test_stop"),
        },
    ];
    let providers = [ProviderKind::Claude, ProviderKind::Codex];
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
                            take_requested_intents_for_test();

                            let recorded =
                                stop_active_turn(provider, &token, policy, "explicit_stop").await;

                            let case = format!("{server:?} {host:?} {provider:?} {policy:?}");
                            assert!(!recorded, "{case}");
                            assert_eq!(fx.take_calls(), Vec::<String>::new(), "{case}");
                            assert!(fx.child_running(), "{case}");
                            assert!(token.cancelled.load(Ordering::SeqCst), "{case}");
                            let intents = take_requested_intents_for_test();
                            assert_eq!(intents, vec![TmuxCleanupIntent::PreserveSession], "{case}");
                            assert_eq!(token.child_pid_value(), Some(fx.pid()), "{case}");
                        }
                    }
                }
            }
            assert_eq!(pid_kill_dispatches_for_test(), 0);
            assert_eq!(tmux_kill_dispatches_for_test(), 0);
        })
    });
}

#[test]
fn a_recorded_agy_stop_reports_no_missing_process_target() {
    let mut fx = Fixture::new();
    crate::logging::test_capture::pin_callsite_interest();
    with_executor_dispatch_seam(|| {
        for (provider, pid) in [
            (ProviderKind::Antigravity, None),
            (ProviderKind::Antigravity, Some(fx.pid())),
            (ProviderKind::Claude, Some(fx.pid())),
            (ProviderKind::Codex, Some(fx.pid())),
        ] {
            let log = tempfile::NamedTempFile::new().unwrap();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(Arc::new(log.reopen().unwrap()))
                .finish();
            let token = Arc::new(CancelToken::new());
            if let Some(pid) = pid {
                token.store_child_pid(pid);
            }
            let outcome = tracing::subscriber::with_default(subscriber, || {
                run(stop_active_turn_with_outcome(
                    &provider,
                    &token,
                    TmuxCleanupPolicy::PreserveSession,
                    "/stop",
                ))
            });
            let case = format!("{provider:?} pid={pid:?}");
            assert!(token.cancelled.load(Ordering::SeqCst), "{case}");
            assert!(outcome.may_clear_inflight(), "{case}");
            assert_eq!(pid_kill_dispatches_for_test(), 0, "{case}");
            assert!(fx.child_running(), "{case}");
            let log = std::fs::read_to_string(log.path()).unwrap();
            assert!(!log.contains("ERROR"), "{case}: {log}");
        }
    });
}

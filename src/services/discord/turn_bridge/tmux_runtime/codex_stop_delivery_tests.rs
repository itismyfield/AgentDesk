//! Real mailbox command admission, canonical PG rows, binding logs and Herdr socket effects.
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery::{
    HerdrDelivery, HerdrNotSent, HerdrStop, admit_herdr_command, interrupt_herdr,
};
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery_hook_test_support::{
    AFTER_HERDR_INTENT, AFTER_IDENTITY, AFTER_SEND, BEFORE_LATE_STOP, TestBindingRoot,
};
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery_test_support::{
    Case, Switch, capture_stop_events,
};
use crate::services::discord::turn_bridge::tmux_runtime::judged_stop::{
    CommandStop, begin_command_stop,
};
use crate::services::discord::turn_bridge::tmux_runtime::stop_host::StopTarget;
use crate::services::discord::turn_bridge::tmux_runtime::stop_host::tests::{
    Fixture, Mark, mark, run,
};
use crate::services::provider::cancel_token_claude_interrupt::{
    HERDR_CANCEL_OVERRIDE, HerdrSubmission, HerdrTurnStart, herdr_stop_settlement_available,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, PANE};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as events};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::Ordering};

#[test]
fn herdr_delivery_sends_once_for_both_providers() {
    with_cases(|case, fx, runtime| {
        use futures::FutureExt as _;
        use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery_hook_test_support::{
            after_herdr_intent, before_late_stop,
        };

        assert!(after_herdr_intent().now_or_never().is_some());
        assert!(before_late_stop().now_or_never().is_some());
        assert_eq!(
            runtime.block_on(case.delivery("/stop")),
            HerdrDelivery::Sent
        );
        let next = runtime.block_on(interrupt_herdr(
            case.shared.pg_pool.as_ref().unwrap(),
            &case.token,
            &case.provider,
        ));
        assert_eq!(
            case.escapes(),
            1,
            "consumed claim must prevent another Escape"
        );
        assert_eq!(next, HerdrDelivery::NotSent(HerdrNotSent::Duplicate));
        assert_eq!(case.escapes(), 1);
        assert!(!StopTarget::for_token(&case.token).reaches_legacy_host());
        assert!(!case.token.cancelled.load(Ordering::SeqCst));
        assert!(fx.take_calls().is_empty());
    });
}

fn with_cases(mut check: impl FnMut(&Case, &Fixture, &tokio::runtime::Runtime)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fx = Fixture::new();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _switch = Switch::on();
    let root = tempfile::tempdir().unwrap();
    let _log = TestBindingRoot::enter(Some(root.path()));
    let db = runtime.block_on(crate::db::auto_queue::test_support::TestPostgresDb::create());
    let pool = runtime.block_on(db.connect_and_migrate());
    for (n, provider) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .enumerate()
    {
        let case = runtime.block_on(Case::new(make, &pool, root.path(), provider, 10 + n as u64));
        let _registry = case.rig.registry_on_this_thread();
        check(&case, &fx, &runtime);
    }
    runtime.block_on(pool.close());
    runtime.block_on(db.drop());
}

fn stale_fence(provider: ProviderKind, identity: bool) {
    let fx = Fixture::new();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _switch = Switch::on();
    let root = tempfile::tempdir().unwrap();
    let _log = TestBindingRoot::enter(Some(root.path()));
    run(async {
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let case = Case::new(make, &pool, root.path(), provider.clone(), 90).await;
        let _registry = case.rig.registry_on_this_thread();
        let (path, owner) = (case.path.clone(), case.owner.clone());
        *AFTER_IDENTITY.lock().unwrap() = Some(Box::new(move || {
            if identity {
                use std::io::Write;
                let record = if provider == ProviderKind::Claude {
                    json!({"type":"user","uuid":"turn-b","message":{"content":"next"}})
                } else {
                    json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-b"}})
                };
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                writeln!(file, "{record}").unwrap();
                if provider == ProviderKind::Claude {
                    writeln!(
                        file,
                        "{}",
                        json!({"type":"assistant","message":{"content":[]}})
                    )
                    .unwrap();
                }
            } else {
                CancelToken::new().prepare_herdr_interrupt(provider, &owner);
            }
        }));
        let result = case.delivery("/stop").await;
        assert_eq!(case.escapes(), 0, "stale fence must prevent effects");
        assert_eq!(
            result,
            HerdrDelivery::NotSent(if identity {
                HerdrNotSent::Identity
            } else {
                HerdrNotSent::Generation
            })
        );
        assert!(fx.take_calls().is_empty());
        pool.close().await;
        db.drop().await;
    });
}

fn user_stop(case: &Case, runtime: &tokio::runtime::Runtime, reason: &str) -> HerdrStop {
    use crate::services::discord::turn_bridge::tmux_runtime::judged_stop::begin_user_stop;
    let stop = begin_user_stop(&case.shared, &case.provider, case.channel, true, reason);
    match runtime.block_on(stop) {
        CommandStop::Herdr(stop) => stop,
        CommandStop::HostRefused => panic!("host refused"),
        _ => panic!("a Herdr turn took another stop path"),
    }
}

fn current_token(case: &Case, runtime: &tokio::runtime::Runtime) -> Option<Arc<CancelToken>> {
    let snapshot = crate::services::discord::mailbox_snapshot(&case.shared, case.channel);
    runtime.block_on(snapshot).cancel_token
}

/// A Codex stop whose own turn ended while the pane began another native turn sends nothing and
/// keeps its intent; it never takes the later turn for its own.
#[test]
fn a_codex_stop_never_takes_a_later_native_turn_for_its_own() {
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        let next = [
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-a"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-b"}}),
        ];
        let lines: String = next.iter().map(|line| format!("{line}\n")).collect();
        let mut rollout = std::fs::OpenOptions::new()
            .append(true)
            .open(&case.path)
            .unwrap();
        std::io::Write::write_all(&mut rollout, lines.as_bytes()).unwrap();
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Identity))
        );
        assert_eq!(case.escapes(), 0);
        let intent = case.token.herdr_interrupt_state().unwrap();
        assert!(intent.user_stop.load(Ordering::SeqCst), "the intent stays");
    });
}

/// Once the reader saw its turn's own start, a rollout rewritten in place to begin with another
/// native turn is never taken for it: nothing is sent and the intent stays.
#[test]
fn a_rollout_rewritten_in_place_never_retargets_a_late_stop() {
    with_cases(|case, _fx, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        let state = case.token.herdr_interrupt_state().unwrap();
        state.submission.lock().unwrap().submission = HerdrSubmission::Unsubmitted;
        state.own_start_observed_for_test(0, "turn-a");
        let (path, observation) = (case.path.clone(), state.clone());
        *BEFORE_LATE_STOP.lock().unwrap() = Some(Box::pin(async move {
            let next =
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-b"}});
            std::fs::write(&path, format!("{next}\n")).unwrap();
            observation.submission.lock().unwrap().submission = HerdrSubmission::Submitted;
        }));
        let inode = |path: &Path| {
            crate::services::tui_o::shadow::capture::file_identity(
                &std::fs::metadata(path).unwrap(),
            )
        };
        let before = inode(&case.path);
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Identity))
        );
        assert_eq!(inode(&case.path), before, "the rollout keeps its inode");
        assert_eq!(case.escapes(), 0);
        assert!(state.user_stop.load(Ordering::SeqCst), "the intent stays");
    });
}

/// Slot and queue identities remain the same, not merely the response or Escape count.
fn assert_same_stop_mailbox(
    before: &crate::services::turn_orchestrator::ChannelMailboxSnapshot,
    after: &crate::services::turn_orchestrator::ChannelMailboxSnapshot,
) {
    assert!(Arc::ptr_eq(
        before.cancel_token.as_ref().unwrap(),
        after.cancel_token.as_ref().unwrap()
    ));
    assert_eq!(after.active_request_owner, before.active_request_owner);
    assert_eq!(after.active_user_message_id, before.active_user_message_id);
    assert_eq!(after.active_turn_nonce, before.active_turn_nonce);
    assert_eq!(after.active_turn_kind, before.active_turn_kind);
    assert_eq!(
        format!("{:?}", after.intervention_queue),
        format!("{:?}", before.intervention_queue)
    );
    assert_eq!(after.pending_user_dispatch, before.pending_user_dispatch);
    assert_eq!(
        after.pending_user_dispatch_source_ids,
        before.pending_user_dispatch_source_ids
    );
    assert_eq!(
        after.active_absorbed_source_ids,
        before.active_absorbed_source_ids
    );
    assert_eq!(after.turn_started_at, before.turn_started_at);
}

/// A cold stop alone is no proof and holds; after the executor's no-attempt exit the exit seal
/// is a policy close, with no Escape and no provider call.
#[test]
fn cold_unsubmitted_stop_closes_only_after_a_no_attempt_exit() {
    use crate::services::provider::herdr_before_start::{
        ExitDecision, finish_execution, seal_exit,
    };
    with_cases(|case, fx, runtime| {
        let state = case.token.herdr_interrupt_state().unwrap();
        state.submission.lock().unwrap().submission = HerdrSubmission::Unsubmitted;
        mark(&case.owner.logical_key, Mark::Absent);
        let reply = runtime.block_on(crate::services::discord::commands::stop::run_slash_stop(
            &case.shared,
            &case.provider,
            case.channel,
        ));
        assert_eq!(
            reply.text(),
            HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Pending)).reply()
        );
        runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
        assert!(state.user_stop.load(Ordering::Acquire));
        // No-proof negative control: the stop alone closes nothing and keeps the token.
        assert_eq!(state.closed_probe(), Some(false));
        assert!(Arc::ptr_eq(
            &current_token(case, runtime).unwrap(),
            &case.token
        ));
        finish_execution(Some(&case.token), false);
        assert_eq!(state.closed_probe(), Some(true));
        let ExitDecision::PolicyClose(proof) = seal_exit(&case.token, false, false) else {
            panic!("a no-attempt exit with a cold stop is a before-start proof");
        };
        assert_eq!(proof.owner, state.owner);
        assert_eq!(proof.turn_nonce.as_str(), case.token.turn_nonce().unwrap());
        assert_eq!(
            seal_exit(&case.token, false, false),
            ExitDecision::PolicyClose(proof),
            "the exit decision is sealed once"
        );
        assert_eq!(
            state.submission.lock().unwrap().submission,
            HerdrSubmission::Unsubmitted
        );
        assert!(!case.token.cancelled.load(Ordering::Acquire));
        assert_eq!(case.escapes(), 0);
        assert!(fx.take_calls().is_empty());
    });
}

#[test]
fn act7_cold_start_accepts_intent_without_marker_then_sends_once() {
    with_cases(|case, fx, runtime| {
        mark(&case.owner.logical_key, Mark::Absent);
        let pending = runtime.block_on(crate::services::discord::commands::stop::run_slash_stop(
            &case.shared,
            &case.provider,
            case.channel,
        ));
        assert!(
            case.token
                .herdr_interrupt_state()
                .unwrap()
                .user_stop
                .load(Ordering::Acquire)
        );
        assert!(!case.token.cancelled.load(Ordering::Acquire));
        assert!(
            crate::services::discord::tmux::recent_turn_stop_for_channel(case.channel).is_none()
        );
        assert_eq!(case.escapes(), 0);
        assert!(pending.text().contains("기다리는"));
        mark(&case.owner.logical_key, Mark::Herdr);
        let state = case.token.herdr_interrupt_state().unwrap();
        let binding_root = events::test_root();
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let _registry = case.rig.registry_on_this_thread();
                let _binding = TestBindingRoot::enter(binding_root.as_deref());
                crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE
                    .set(true);
                state.own_start_observed_for_test(1, "turn-a");
            });
            runtime.block_on(async {
                while !reader.is_finished() {
                    tokio::task::yield_now().await;
                }
            });
            reader.join().unwrap();
        });
        assert_eq!(case.escapes(), 1);
        assert_eq!(
            runtime.block_on(interrupt_herdr(
                case.shared.pg_pool.as_ref().unwrap(),
                &case.token,
                &case.provider
            )),
            HerdrDelivery::NotSent(HerdrNotSent::Duplicate)
        );
        assert_eq!(case.escapes(), 1);
        assert!(fx.take_calls().is_empty());
    });
}

#[path = "herdr_http_cancel_tests.rs"]
mod http_cancel;

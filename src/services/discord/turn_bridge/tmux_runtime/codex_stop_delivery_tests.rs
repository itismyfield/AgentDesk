//! Real mailbox command admission, canonical PG rows, binding logs and Herdr socket effects.
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery::{
    HerdrDelivery, HerdrNotSent, HerdrStop, interrupt_herdr,
};
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery_hook_test_support::{
    AFTER_SEND, TestBindingRoot,
};
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery_test_support::{
    Case, Switch,
};
use crate::services::discord::turn_bridge::tmux_runtime::judged_stop::CommandStop;
use crate::services::discord::turn_bridge::tmux_runtime::stop_host::StopTarget;
use crate::services::discord::turn_bridge::tmux_runtime::stop_host::tests::Fixture;
use crate::services::provider::ProviderKind;
use crate::services::tui_prompt_dedupe::{self as dedupe};
use serde_json::json;
use std::sync::atomic::Ordering;

#[test]
fn herdr_delivery_sends_once_for_both_providers() {
    with_cases(|case, fx, runtime| {
        use futures::FutureExt as _;
        use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery_hook_test_support::{
            after_herdr_intent, before_late_stop,
        };

        assert!(after_herdr_intent().now_or_never().is_some());
        assert!(before_late_stop().now_or_never().is_some());
        // A Claude input instant is what starts the restored input cleanup after the Escape.
        let state = case.token.herdr_interrupt_state().unwrap();
        if matches!(case.provider, ProviderKind::Claude) {
            use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
            let start = HerdrTurnStart {
                execution_nonce: "claude-stop-cleanup".into(),
                source: std::env::temp_dir().join("claude-stop-cleanup-absent.jsonl"),
                file: None,
                offset: 0,
                submitted_at: Some(chrono::Utc::now()),
            };
            assert!(state.turn_start.set(start).is_ok());
        }
        assert_eq!(
            runtime.block_on(case.delivery("/stop")),
            HerdrDelivery::Sent
        );
        // A confirmed Claude Escape is what lets the reader end a turn it met unanswered.
        assert_eq!(
            state.stop_sent.get().is_some(),
            matches!(case.provider, ProviderKind::Claude)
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
        if case.provider == ProviderKind::Claude {
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                    {"type":"tool_use","id":"bash","name":"Bash","input":{}}
                ]}
            }));
            case.claude_tool_hook(
                crate::services::claude_tui::hook_server::HookEventKind::PreToolUse,
                "bash",
            );
        }
        let _registry = case.rig.registry_on_this_thread();
        check(&case, &fx, &runtime);
    }
    runtime.block_on(pool.close());
    runtime.block_on(db.drop());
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

#[test]
fn herdr_writer_unwinding_after_its_escape_keeps_the_claim_spent() {
    with_cases(|case, _fx, runtime| {
        *AFTER_SEND.lock().unwrap() = Some(Box::new(|| panic!("writer unwinds after its Escape")));
        assert_eq!(
            user_stop(case, runtime, "!stop"),
            HerdrStop::Requested(HerdrDelivery::Indeterminate)
        );
        assert_eq!(case.escapes(), 1);
        let pool = case.shared.pg_pool.as_ref().unwrap();
        assert_eq!(
            runtime.block_on(interrupt_herdr(pool, &case.token, &case.provider)),
            HerdrDelivery::NotSent(HerdrNotSent::Duplicate),
            "an uncertain Escape is never sent again"
        );
        assert_eq!(case.escapes(), 1);
    });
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

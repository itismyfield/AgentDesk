use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedLocation, SourceRef};
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};

#[test]
fn codex_actual_composer_entry_preserves_modal_busy_and_capture_failure() {
    assert_eq!(
        (COMPOSER_READY_WAIT, SOURCE_WAIT),
        (Duration::from_secs(15), Duration::from_secs(60))
    );
    let short = Duration::from_millis(200);
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let nonce = "e-codex-composer";
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: "e-codex-composer".into(),
        owner_node: NODE.into(),
        runtime_root: "test".into(),
    };
    let record = HostedExecution {
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: nonce.into(),
        owner,
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(rig.expected(nonce)),
        source_ref: SourceRef {
            runtime_root: "test".into(),
            channel: "1".into(),
            provider: "claude".into(),
            logical_key: "e-codex-composer".into(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
    };
    let target = crate::services::session_host::herdr_endpoints()
        .target(&record)
        .unwrap();
    let cancelled = CancelToken::new();
    cancelled
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let requests_before = rig.requests().len();
    assert_eq!(
        composer_ready(&target, Some(&cancelled), short, "/fixture/workspace").unwrap_err(),
        PROMPT_READY_CANCELLED_ERROR
    );
    assert_eq!(rig.requests().len(), requests_before);
    for (name, screen) in [
        (
            "modal",
            Some("Approval required\n› 1. Yes\ngpt-5.4 xhigh · /tmp"),
        ),
        (
            "busy",
            Some("• Working (1s • esc to interrupt)\n\n› \ngpt-5.4 xhigh · /tmp"),
        ),
        ("startup update", Some("Update available · 0.160.0 → 9.9.9\n› 1. Update now\n  2. Skip\n  3. Skip until next version\nenter continue · esc skip\n›\ngpt-5.4 xhigh · /tmp")),
        ("capture failure", None),
    ] {
        rig.answer("pane.read", screen.map_or_else(|| serde_json::json!({"type":"ok"}), |text| serde_json::json!({"type":"pane_read", "read":{"pane_id":PANE, "source":"recent_unwrapped", "text":text, "revision":1, "truncated":false}})));
        assert!(
            composer_ready(&target, None, short, "/fixture/workspace").is_err(),
            "codex_composer_preserves_input_contract: {name}"
        );
        assert!(
            rig.sends().is_empty(),
            "codex_composer_zero_mutation_contract: {name}"
        );
    }
    rig.answer("pane.read", serde_json::json!({"type":"pane_read", "read":{"pane_id":PANE, "source":"recent_unwrapped", "text":"\n› human draft\ngpt-5.4 xhigh · /tmp", "revision":2, "truncated":false}}));
    assert!(
        composer_ready(&target, None, short, "/fixture/workspace").is_ok(),
        "codex_human_finished_composer_progress_contract"
    );
    assert!(rig.sends().is_empty());
}

#[test]
fn both_native_input_plans_stop_on_possibly_landed_keys_without_retrying() {
    use crate::services::claude_tui::{host_input as claude, input::TuiInputAction as ClaudeAction};
    use crate::services::codex_tui::{host_input as codex, input::TuiInputAction as CodexAction};
    for (claude, answered) in [(true, 0), (true, 1), (false, 0), (false, 1)] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true, Some(idle.root.path().join("absent-admission-stop")),
            ),
        );
        let target = crate::services::session_host::herdr_endpoints().target(&idle.row).unwrap();
        rig.answer_sends_then_leave_unanswered(answered);
        let run = if claude {
            claude::run_herdr(&target, &[
                ClaudeAction::Literal("one payload".into()),
                ClaudeAction::Enter,
                ClaudeAction::Escape,
            ], None)
        } else {
            codex::run_herdr(&target, &[
                CodexAction::Literal("one payload".into()),
                CodexAction::Enter,
                CodexAction::Escape,
            ], None).run
        };
        assert!(matches!(&run, InputRun::Indeterminate {
            confirmed,
            cause: claude::StopCause::Send(_),
        } if *confirmed == answered), "{run:?}");
        assert!(!run.unsent());
        let sends = rig.sends();
        assert_eq!(sends.len(), answered + 1, "{sends:?}");
        assert_eq!(sends[0]["text"], "one payload");
        if answered == 1 {
            assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
        }
    }
}

#[test]
fn codex_compact_checks_the_composer_before_paste_and_enter() {
    use crate::services::claude_tui::input::compact::Outcome;
    let ready = "› \n\n  gpt-5.4 · Fast off · Context 100% left";
    let staged = "› /compact\n\n  gpt-5.4 · Fast off · Context 100% left";
    let active = "• Working (1s • esc to interrupt)\n› \n\n  gpt-5.4 · Fast off · Context 100% left";
    let modal = "Approval required\n› 1. Yes\n\n  gpt-5.4 · Fast off · Context 100% left";
    for (first, after, expected_writes) in [
        (active, staged, 0),
        (modal, staged, 0),
        (ready, active, 1),
        (ready, modal, 1),
        (ready, staged, 2),
    ] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true, Some(idle.root.path().join("absent-admission-stop")),
            ),
        );
        let target = crate::services::session_host::herdr_endpoints().target(&idle.row).unwrap();
        let reply = |screen: &str| serde_json::json!({"type":"pane_read", "read":{
            "pane_id":PANE, "source":"recent_unwrapped", "text":screen,
            "revision":2, "truncated":false,
        }});
        rig.answer("pane.read", reply(first));
        rig.answer_after_send("pane.read", reply(after));
        let result = crate::services::codex_tui::input::compact::send(
            &target, &idle.row.owner.logical_key, &|| true,
        );
        assert!(matches!((expected_writes, &result),
            (0, Outcome::Refused(_)) | (1, Outcome::Indeterminate(_)) | (2, Outcome::Sent)
        ), "{first:?} → {after:?}: {result:?}");
        let sends = rig.sends();
        assert_eq!(sends.len(), expected_writes, "{sends:?}");
        if expected_writes > 0 {
            assert_eq!(sends[0]["text"], "\x1b[200~/compact\x1b[201~");
        }
        if expected_writes == 2 {
            assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
        }
    }
}






fn composer_reply(screen: &str) -> serde_json::Value {
    serde_json::json!({"type":"pane_read", "read":{
        "pane_id":PANE, "source":"recent_unwrapped", "text":screen, "revision":1, "truncated":false,
    }})
}

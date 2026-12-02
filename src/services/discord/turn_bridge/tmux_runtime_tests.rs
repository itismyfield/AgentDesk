use super::*;
use std::time::Duration;

const RAW_SUBAGENT: &str = r#"<subagent_notification>
{"agent_path":"/tmp/private-agent","status":{"completed":"Read-only review complete.\n\n1. Check relay path."}}
</subagent_notification>"#;
const CHROME_RAW_SUBAGENT: &str = "No response requested.\n<subagent_notification>{\"agent_path\":\"/tmp/private-agent\",\"status\":{\"completed\":\"Read-only review complete.\"}}</subagent_notification>";

#[cfg(unix)]
#[test]
fn provider_interrupt_on_keeps_the_session_and_uses_only_the_planned_key() {
    use super::stop_host::tests::{Fixture, bound_token, run};
    use crate::services::session_host::TmuxHost;

    let fixture = Fixture::new();
    let name = "stop-fixture";
    let token = bound_token(&ProviderKind::Codex, name);
    run(async {
        let outcome = interrupt_provider_cli_turn(&ProviderKind::Codex, &token, "cancel").await;
        assert!(outcome.sent_keys, "{outcome:?}");
        assert!(TmuxHost.legacy_has_session_for_test(name));
        let calls = fixture.take_calls();
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.starts_with("send-keys "))
                .count(),
            1
        );
        assert!(
            calls
                .iter()
                .any(|call| call == "send-keys -t =stop-fixture: Escape"),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("kill-")),
            "{calls:?}"
        );
    });
}

#[test]
fn stale_inflight_message_hides_raw_subagent_notification() {
    let message = stale_inflight_message(RAW_SUBAGENT);

    assert!(message.contains("Subagent completed"));
    assert!(message.contains("Read-only review complete."));
    assert!(message.contains("[Interrupted by restart]"));
    assert!(!message.contains("<subagent_notification>"));
    assert!(!message.contains("agent_path"));
    assert!(!message.contains("/tmp/private-agent"));
    assert!(!message.contains("{\""));
}

#[cfg(unix)]
#[test]
fn issue_4112_pipe_interrupt_sends_sigint_and_marks_stopped() {
    let _guard = SIGINT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    super::stop_host::tests::run(async {
        let _ = process_table::take_sigint_test_events();
        let session_name = format!("pipe-cancel-{}", uuid::Uuid::new_v4());
        let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        crate::services::session_backend::insert_process_session(
            session_name.clone(),
            crate::services::session_backend::SessionHandle::TestProcess { pid: 4112, alive },
        );
        let token = std::sync::Arc::new(CancelToken::new());
        token.store_child_pid(4112);

        let outcome =
            interrupt_provider_cli_turn(&ProviderKind::Claude, &token, "explicit_stop").await;

        assert_eq!(process_table::take_sigint_test_events(), vec![4112]);
        assert_eq!(outcome.tmux_session, None);
        assert_eq!(outcome.fallback_sigint_pid, Some(4112));
        assert!(outcome.missing_tmux_session);
        assert!(!outcome.sigint_target_missing);
        assert!(crate::services::session_backend::process_session_was_stopped(&session_name));
        assert!(!crate::services::session_backend::process_session_is_alive(
            &session_name
        ));
    });
}

#[test]
fn issue_4112_preserve_session_cancel_does_not_mark_process_backend_stopped() {
    let session_name = format!("pipe-preserve-mark-only-{}", uuid::Uuid::new_v4());
    let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    crate::services::session_backend::insert_process_session(
        session_name.clone(),
        crate::services::session_backend::SessionHandle::TestProcess {
            pid: 44_112,
            alive: alive.clone(),
        },
    );
    let token = std::sync::Arc::new(CancelToken::new());
    token.store_child_pid(44_112);

    let termination_recorded =
        cancel_active_token(&token, TmuxCleanupPolicy::PreserveSession, "auto_heal");

    assert!(!termination_recorded);
    assert!(token.cancelled.load(Ordering::Relaxed));
    assert!(!crate::services::session_backend::process_session_was_stopped(&session_name));
    assert!(crate::services::session_backend::process_session_is_alive(
        &session_name
    ));

    if let Some(handle) = crate::services::session_backend::remove_process_session(&session_name) {
        crate::services::session_backend::terminate_process_handle(handle);
    }
}
